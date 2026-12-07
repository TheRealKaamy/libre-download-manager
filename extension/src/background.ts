// rdm browser integration.
//
// Every download the browser starts is paused for a moment and offered to rdm
// through the native-messaging host `rdm_bridge` (the `rdm-nmh` program). rdm
// decides with the user's settings (file types, sites to leave alone, on/off) and
// answers whether it takes it. Taken: the browser's own download is cancelled and
// removed from its list. Not taken, or rdm can't be reached: it simply continues.
//
// "Download with rdm" in the menu of a link, video or audio always goes to rdm.
//
// Private-window downloads always stay in the browser (they would end up in rdm's
// list otherwise).

const HOST = "rdm_bridge";
const MENU_ID = "rdm-download";

const api: WebExt = typeof browser !== "undefined" && browser ? browser : chrome;
const isFirefox = api.runtime.getURL("").startsWith("moz-extension:");

interface CaptureMsg {
  type: "capture";
  url: string;
  referer?: string;
  cookies?: string;
  user_agent?: string;
  file_name?: string;
  size?: number;
  mime?: string;
  forced: boolean;
}

function webAddress(url: string | undefined): url is string {
  return !!url && /^https?:\/\//i.test(url);
}

/** The browser's cookies for `url`, as a Cookie header value. */
async function cookieHeader(url: string): Promise<string | undefined> {
  try {
    const details: { url: string; firstPartyDomain?: null } = { url };
    // Firefox with first-party isolation needs this to return anything.
    if (isFirefox) details.firstPartyDomain = null;
    const list = await api.cookies.getAll(details);
    const header = list.map((c) => `${c.name}=${c.value}`).join("; ");
    return header || undefined;
  } catch {
    return undefined;
  }
}

/** Show a problem on the toolbar button (or clear it). */
async function setProblem(problem: string | null): Promise<void> {
  try {
    await api.action.setBadgeText({ text: problem ? "!" : "" });
    if (problem) await api.action.setBadgeBackgroundColor({ color: "#c62828" });
    await api.action.setTitle({
      title: problem ? `rdm: ${problem}. Downloads stay in the browser.` : "rdm is ready",
    });
  } catch {
    // The button can't be changed (old browser): nothing else to do.
  }
}

/** Offer a download to rdm. True when rdm takes it. */
async function offer(msg: CaptureMsg): Promise<boolean> {
  try {
    const reply = await api.runtime.sendNativeMessage(HOST, msg);
    if (reply && typeof reply.error === "string") {
      await setProblem(reply.error);
      return false;
    }
    await setProblem(null);
    return reply?.taken === true;
  } catch (e) {
    // Usually: rdm isn't set up for this browser (Options > Browsers in rdm).
    await setProblem(e instanceof Error ? e.message : String(e));
    return false;
  }
}

/** Download ids already handled (Chromium may report one twice). */
const seen = new Set<number>();

async function onDownload(item: DownloadItem): Promise<void> {
  const url = item.finalUrl || item.url;
  if (seen.has(item.id) || item.incognito || !webAddress(url)) return;
  if (item.byExtensionId && item.byExtensionId === api.runtime.id) return;
  seen.add(item.id);
  try {
    await api.downloads.pause(item.id);
  } catch {
    // Finished already (a small file) or failed: leave it alone.
    return;
  }
  const size = item.totalBytes > 0 ? item.totalBytes : (item.fileSize ?? 0);
  const taken = await offer({
    type: "capture",
    url,
    referer: item.referrer || undefined,
    cookies: await cookieHeader(url),
    user_agent: navigator.userAgent,
    file_name: item.filename || undefined,
    size: size > 0 ? size : undefined,
    mime: item.mime || undefined,
    forced: false,
  });
  if (taken) {
    await api.downloads.cancel(item.id).catch(() => {});
    await api.downloads.erase({ id: item.id }).catch(() => {});
  } else {
    await api.downloads.resume(item.id).catch(() => {});
  }
}

// Chromium knows the file name (from the server's headers) only once it asks for
// it; Firefox already knows it when the download is created.
if (!isFirefox && api.downloads.onDeterminingFilename) {
  api.downloads.onDeterminingFilename.addListener((item, suggest) => {
    suggest();
    void onDownload(item);
  });
} else {
  api.downloads.onCreated.addListener((item) => void onDownload(item));
}

function makeMenu(): void {
  api.contextMenus
    .removeAll()
    .then(() =>
      api.contextMenus.create({
        id: MENU_ID,
        title: "Download with rdm",
        contexts: ["link", "video", "audio"],
      }),
    )
    .catch(() => {});
}
api.runtime.onInstalled.addListener(makeMenu);
api.runtime.onStartup.addListener(makeMenu);

api.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId !== MENU_ID || tab?.incognito) return;
  const url = info.linkUrl || info.srcUrl;
  if (!webAddress(url)) return;
  void (async () => {
    await offer({
      type: "capture",
      url,
      referer: info.pageUrl,
      cookies: await cookieHeader(url),
      user_agent: navigator.userAgent,
      forced: true,
    });
  })();
});

// The toolbar button checks the connection to rdm.
api.action.onClicked.addListener(() => {
  void (async () => {
    try {
      const r = await api.runtime.sendNativeMessage(HOST, { type: "ping" });
      await setProblem(r?.ok ? null : String(r?.error ?? "no answer"));
    } catch (e) {
      await setProblem(e instanceof Error ? e.message : String(e));
    }
  })();
});
