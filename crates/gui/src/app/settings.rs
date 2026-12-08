//! The user's settings in the app: shown at once, saved at once, and the
//! window's own preferences (theme, font, zoom, columns) applied when they load.

use std::time::{Duration, Instant};

use rdm_ipc::api::{Columns, Settings, SettingsPatch, SettingsReq};

use super::{Density, RdmApp, theme_from_str, theme_str};
use crate::store::Col;
use crate::win::Win;

const URL_HISTORY_MAX: usize = 50;
const ZOOM_STEPS: [f32; 9] = [0.75, 0.85, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5];

impl RdmApp {
    /// Change some settings. The window shows the change at once; if the host
    /// refuses it, the stored settings come back.
    pub(crate) fn update_settings(&mut self, p: SettingsPatch) {
        if p.is_empty() {
            return;
        }
        // The folder new downloads go to shows at once too.
        if let (Some(d), Some(i)) = (p.default_dir.as_ref(), self.store.info.as_mut())
            && !d.is_empty()
        {
            i.default_dir.clone_from(d);
        }
        self.store.settings.apply(p.clone());
        self.request(SettingsReq::Update(Box::new(p)));
    }

    /// The stored settings arrived (at start, or after a change was refused): the
    /// window's own preferences take effect, and Options shows them.
    pub(crate) fn settings_loaded(&mut self, s: Settings) {
        if (s.zoom - 1.0).abs() > f32::EPSILON {
            self.pending_zoom = Some(s.zoom.clamp(0.5, 3.0));
        }
        self.load_columns(&s.columns);
        if let Some(f) = crate::theme::UiFont::from_key(&s.font)
            && f != self.font
        {
            self.font = f;
            self.pending_font = Some(f);
        }
        if std::env::var_os("RDM_THEME").is_none()
            && let Some(t) = theme_from_str(&s.theme)
        {
            self.pending_theme = Some(t);
        }
        self.density = if s.density == "compact" {
            Density::Compact
        } else {
            Density::Comfortable
        };
        for w in &mut self.wins {
            if let Win::Options(o) = &mut w.win {
                o.load(&s);
            }
        }
        self.store.settings = s;
    }

    pub(crate) fn set_theme(&mut self, t: egui::ThemePreference) {
        self.pending_theme = Some(t);
        self.update_settings(SettingsPatch {
            theme: Some(theme_str(t).into()),
            ..SettingsPatch::default()
        });
    }

    pub(crate) fn set_font(&mut self, f: crate::theme::UiFont) {
        if f != self.font {
            self.font = f;
            self.pending_font = Some(f);
            self.update_settings(SettingsPatch {
                font: Some(f.key().into()),
                ..SettingsPatch::default()
            });
        }
    }

    pub(crate) fn set_density(&mut self, d: Density) {
        self.density = d;
        let key = match d {
            Density::Comfortable => "comfortable",
            Density::Compact => "compact",
        };
        self.update_settings(SettingsPatch {
            density: Some(key.into()),
            ..SettingsPatch::default()
        });
    }

    /// Columns and widths, saved after a change settles (not on every drag frame).
    pub(crate) fn columns_changed(&mut self) {
        self.columns_dirty = Some(Instant::now());
    }

    pub(super) fn save_columns_if_settled(&mut self, ctx: &egui::Context) {
        let Some(t) = self.columns_dirty else {
            return;
        };
        if ctx.input(|i| i.pointer.any_down()) || t.elapsed() < Duration::from_millis(400) {
            ctx.request_repaint_after(Duration::from_millis(450));
            return;
        }
        self.columns_dirty = None;
        let columns = Columns {
            visible: self.columns.iter().map(|c| c.key().to_string()).collect(),
            widths: self
                .widths
                .iter()
                .map(|(c, w)| (c.key().to_string(), w.round()))
                .collect(),
        };
        self.update_settings(SettingsPatch {
            columns: Some(columns),
            ..SettingsPatch::default()
        });
    }

    fn load_columns(&mut self, saved: &Columns) {
        let cols: Vec<Col> = saved
            .visible
            .iter()
            .filter_map(|k| Col::from_key(k))
            .collect();
        if cols.contains(&Col::Name) {
            self.columns = cols;
        }
        for (k, w) in &saved.widths {
            if let Some(c) = Col::from_key(k) {
                self.widths.insert(c, w.clamp(40.0, 1200.0));
            }
        }
    }

    pub(super) fn zoom(&mut self, ctx: &egui::Context, dir: i8) {
        let z = ctx.zoom_factor();
        let next = match dir {
            0 => 1.0,
            d if d > 0 => ZOOM_STEPS
                .iter()
                .copied()
                .find(|s| *s > z + 0.01)
                .unwrap_or(z),
            _ => ZOOM_STEPS
                .iter()
                .rev()
                .copied()
                .find(|s| *s < z - 0.01)
                .unwrap_or(z),
        };
        ctx.set_zoom_factor(next);
        self.update_settings(SettingsPatch {
            zoom: Some(next),
            ..SettingsPatch::default()
        });
    }

    /// An address was added through Add URL: first in its history.
    pub(super) fn remember_url(&mut self, url: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        let mut h = self.store.settings.add_url_history.clone();
        h.retain(|u| u != url);
        h.insert(0, url.to_string());
        h.truncate(URL_HISTORY_MAX);
        self.update_settings(SettingsPatch {
            add_url_history: Some(h),
            ..SettingsPatch::default()
        });
    }
}
