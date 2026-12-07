// The small part of the WebExtension API this extension uses. Chromium (`chrome`)
// and Firefox (`browser`) both return promises from these calls in Manifest V3.

interface DownloadItem {
  id: number;
  url: string;
  finalUrl?: string;
  referrer?: string;
  filename: string;
  mime?: string;
  totalBytes: number;
  fileSize?: number;
  state: "in_progress" | "interrupted" | "complete";
  incognito: boolean;
  byExtensionId?: string;
}

interface Cookie {
  name: string;
  value: string;
}

interface MenuClickInfo {
  menuItemId: string | number;
  linkUrl?: string;
  srcUrl?: string;
  pageUrl?: string;
  selectionText?: string;
  frameId?: number;
}

interface Tab {
  id?: number;
  url?: string;
  incognito: boolean;
}

interface InjectionResult<T> {
  result?: T;
}

interface Event<F> {
  addListener(f: F): void;
}

interface WebExt {
  runtime: {
    id: string;
    getURL(path: string): string;
    sendNativeMessage(host: string, message: object): Promise<any>;
    onInstalled: Event<() => void>;
    onStartup: Event<() => void>;
  };
  downloads: {
    onCreated: Event<(item: DownloadItem) => void>;
    onDeterminingFilename?: Event<
      (item: DownloadItem, suggest: (s?: { filename: string }) => void) => boolean | void
    >;
    pause(id: number): Promise<void>;
    resume(id: number): Promise<void>;
    cancel(id: number): Promise<void>;
    erase(query: { id: number }): Promise<number[]>;
    search(query: { id: number }): Promise<DownloadItem[]>;
  };
  scripting: {
    executeScript<T>(d: {
      target: { tabId: number; frameIds?: number[] };
      func: () => T;
    }): Promise<InjectionResult<T>[]>;
  };
  cookies: {
    getAll(details: { url: string; firstPartyDomain?: string | null }): Promise<Cookie[]>;
  };
  contextMenus: {
    create(p: { id: string; title: string; contexts: string[] }): void;
    removeAll(): Promise<void>;
    onClicked: Event<(info: MenuClickInfo, tab?: Tab) => void>;
  };
  action: {
    setBadgeText(d: { text: string }): Promise<void>;
    setBadgeBackgroundColor(d: { color: string }): Promise<void>;
    setTitle(d: { title: string }): Promise<void>;
    onClicked: Event<() => void>;
  };
}

declare const chrome: WebExt;
declare const browser: WebExt | undefined;
