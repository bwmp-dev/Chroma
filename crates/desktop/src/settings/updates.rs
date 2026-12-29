use super::*;
use ::library::update::{self, CHROMA};

#[derive(Default)]
pub(super) struct Updates {
    offer: Option<update::Release>,
    ready: Option<update::Ready>,
    busy: bool,
    message: Option<SharedString>,
}

impl SettingsPanel {
    pub(super) fn schedule_updates(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                if this
                    .update(cx, |panel, cx| panel.check_updates(cx))
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_hours(12))
                    .await;
            }
        })
        .detach();
    }

    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.updates.busy || self.updates.offer.is_some() {
            return;
        }
        self.updates.busy = true;
        self.updates.message = Some("Checking GitHub for updates…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async { update::check(&CHROMA) }).await;
            this.update(cx, |panel, cx| {
                panel.updates.busy = false;
                panel.updates.message = match result {
                    Ok(None) => Some("You’re up to date.".into()),
                    Ok(Some(release)) => {
                        panel.updates.offer = Some(release);
                        cx.emit(SettingsEvent::UpdateAvailable);
                        None
                    }
                    Err(message) => Some(message.into()),
                };
                cx.notify();
            })
        })
        .detach();
    }

    fn update_clicked(&mut self, cx: &mut Context<Self>) {
        if self.updates.busy {
            return;
        }
        let Some(offer) = self.updates.offer.clone() else {
            return self.check_updates(cx);
        };
        if !offer.can_install() {
            cx.open_url(&offer.page);
            return;
        }
        self.updates.busy = true;
        self.updates.message = Some("Downloading and verifying the installer…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { update::prepare(&CHROMA, offer) })
                .await;
            this.update(cx, |panel, cx| match result {
                Ok(ready) => {
                    panel.updates.ready = Some(ready);
                    cx.emit(SettingsEvent::UpdateReady);
                }
                Err(message) => {
                    panel.updates.busy = false;
                    panel.updates.message = Some(message.into());
                    cx.notify();
                }
            })
        })
        .detach();
    }

    pub fn finish_update(&mut self, safe: bool, cx: &mut Context<Self>) {
        let Some(ready) = self.updates.ready.take() else {
            return;
        };
        self.updates.busy = false;
        if !safe || self.section != SettingsSection::Startup || self.applying || self.is_dirty(cx) {
            self.updates.message =
                Some("Update paused. Finish your edits and retry from this page.".into());
        } else if let Err(message) = ready.install() {
            self.updates.message = Some(message.into());
        } else {
            cx.quit();
        }
        cx.notify();
    }

    pub(super) fn update_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let offer = self.updates.offer.as_ref();
        let install = offer.is_some_and(update::Release::can_install);
        let dirty = install && (self.applying || self.is_dirty(cx));
        let title = match offer {
            Some(r) => format!("Chroma {} available", r.version),
            None => format!("Chroma {}", CHROMA.current),
        };
        let description = if dirty {
            "Apply or revert your changes before updating.".into()
        } else if let Some(message) = &self.updates.message {
            message.clone()
        } else if install {
            "Save any replay first. Updating restarts Chroma and clears the replay buffer.".into()
        } else {
            "Open GitHub to download this version manually.".into()
        };
        let label = match (offer, install) {
            (None, _) => "Check for updates",
            (_, true) => "Update and restart",
            _ => "View release",
        };
        self.row(
            title,
            Some(description),
            Button::new("chroma-update")
                .outline()
                .small()
                .label(label)
                .loading(self.updates.busy)
                .disabled(self.updates.busy || dirty)
                .on_click(cx.listener(|panel, _, _, cx| panel.update_clicked(cx))),
            cx,
        )
        .into_any_element()
    }
}
