//! The browser service: downloads and link lists the browser add-on offers,
//! and setting up browsers to use it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rdm_ipc::api::{
    AddOutcome, AddRequest, BROWSER_CAPTURE_KEY, BROWSER_SKIP_SITES_KEY, BROWSER_TYPES_DEFAULT,
    BROWSER_TYPES_KEY, BrowserReq, BrowserSetup, BrowserView, Capture, ErrorCode, Event, LinkBatch,
    Reply,
};
use tracing::{debug, info};

use crate::browsers;
use crate::capture::{MAX_WAITING, Rules, clean_links, decide};
use crate::ctx::{ApiResult, err, internal};
use crate::host::Host;

#[derive(Default)]
pub(crate) struct Browser {
    /// Downloads taken from the browser that the window hasn't fetched yet.
    captures: Mutex<VecDeque<Capture>>,
    /// Link lists from the browser that the window hasn't fetched yet.
    link_batches: Mutex<VecDeque<LinkBatch>>,
}

/// Keep at most [`MAX_WAITING`]: a window that never comes shouldn't make the
/// queue grow forever.
fn push_bounded<T>(q: &Mutex<VecDeque<T>>, v: T) {
    if let Ok(mut q) = q.lock() {
        q.push_back(v);
        while q.len() > MAX_WAITING {
            q.pop_front();
        }
    }
}

fn drain<T>(q: &Mutex<VecDeque<T>>) -> Vec<T> {
    q.lock()
        .map(|mut q| q.drain(..).collect())
        .unwrap_or_default()
}

impl Host {
    pub(crate) async fn handle_browser(self: &Arc<Self>, r: BrowserReq) -> ApiResult<Reply> {
        match r {
            BrowserReq::Capture(c) => self.capture(c).await,
            BrowserReq::Take => Ok(Reply::Captures(drain(&self.browser.captures))),
            BrowserReq::CaptureLinks(b) => Ok(self.capture_links(b).await),
            BrowserReq::TakeLinks => Ok(Reply::LinkBatches(drain(&self.browser.link_batches))),
            BrowserReq::List => Ok(Reply::Browsers(self.browsers())),
            BrowserReq::Setup { id } => self.setup_browser(&id).await.map(Reply::BrowserSetup),
        }
    }

    async fn capture_rules(&self) -> Rules {
        let enabled = self.ctx.setting::<bool>(BROWSER_CAPTURE_KEY).await;
        let types = self.ctx.setting::<String>(BROWSER_TYPES_KEY).await;
        let sites = self.ctx.setting::<String>(BROWSER_SKIP_SITES_KEY).await;
        Rules::new(
            enabled.unwrap_or(true),
            types.as_deref().unwrap_or(BROWSER_TYPES_DEFAULT),
            sites.as_deref().unwrap_or_default(),
        )
    }

    /// A download the browser started. The answer says whether rdm takes it.
    async fn capture(self: &Arc<Self>, c: Capture) -> ApiResult<Reply> {
        if let Err(why) = decide(&c, &self.capture_rules().await) {
            debug!(?why, "left to the browser");
            return Ok(Reply::Captured(false));
        }
        info!(forced = c.forced, "download taken from the browser");
        if self.ctx.cfg.interactive {
            // The window checks the address and shows File Info; it may be closed
            // now (tray), so the download waits here until it asks.
            push_bounded(&self.browser.captures, c);
            self.ctx.emit(Event::Captured);
            return Ok(Reply::Captured(true));
        }
        // No window: add and start it.
        let req = AddRequest {
            url: c.url,
            file_name: c.file_name,
            referer: c.referer,
            cookies: c.cookies,
            user_agent: c.user_agent,
            start: true,
            ..AddRequest::default()
        };
        match self.add(req).await? {
            AddOutcome::Added(_) => {}
            // Already in the list: the browser shouldn't download it again either.
            other => debug!(?other, "already known"),
        }
        Ok(Reply::Captured(true))
    }

    /// Links the user chose in the browser. Always taken (the user asked for
    /// rdm); the window shows them as a list to pick from.
    async fn capture_links(self: &Arc<Self>, mut b: LinkBatch) -> Reply {
        clean_links(&mut b);
        if b.links.is_empty() {
            return Reply::Captured(false);
        }
        info!(links = b.links.len(), "links taken from the browser");
        if self.ctx.cfg.interactive {
            push_bounded(&self.browser.link_batches, b);
            self.ctx.emit(Event::Captured);
            return Reply::Captured(true);
        }
        // No window: add and start each.
        for l in b.links {
            let req = AddRequest {
                url: l.url,
                referer: b.page.clone(),
                cookies: l.cookies,
                user_agent: b.user_agent.clone(),
                start: true,
                ..AddRequest::default()
            };
            if let Err(e) = self.add(req).await {
                debug!(%e, "a link from the browser wasn't added");
            }
        }
        Reply::Captured(true)
    }

    fn browsers(&self) -> Vec<BrowserView> {
        let own = self.ctx.cfg.browser.as_ref().map(|p| p.own.as_path());
        rdm_platform::browsers::BROWSERS
            .iter()
            .map(|b| browsers::view(b, own))
            .collect()
    }

    async fn setup_browser(&self, id: &str) -> ApiResult<BrowserSetup> {
        let b = rdm_platform::browsers::by_id(id)
            .ok_or_else(|| err(ErrorCode::NotFound, format!("no browser called {id}")))?;
        let p = self.ctx.cfg.browser.clone().ok_or_else(|| {
            err(
                ErrorCode::Unsupported,
                "browser setup isn't available in this mode",
            )
        })?;
        tokio::task::spawn_blocking(move || browsers::setup(&b, &p))
            .await
            .map_err(internal)?
    }
}
