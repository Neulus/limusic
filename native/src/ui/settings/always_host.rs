use gpui::{div, prelude::*, px, Context};
use gpui_component::input::Input;

use super::super::toast;
use super::super::together::{self, SetFlag};
use super::rows::{self, Row, Section};
use super::Settings;
use crate::i18n::{ft, t};
use crate::theme;

impl Settings {
    pub(super) fn listen_along(&self, cx: &Context<Self>) -> Section {
        let (always_hosts, auto_admits) = {
            let room = together::model(cx).read(cx);
            (room.always_host_as().is_some(), room.auto_admits())
        };
        let name = self.display_name.clone();
        let always_host = rows::switch("always-host", always_hosts, move |on, _, cx| {
            let username = name.read(cx).value().trim().to_owned();
            match (on, username.is_empty()) {
                (false, _) => together::set_always_host(None, cx),
                (true, false) => together::set_always_host(Some(username), cx),
                (true, true) => toast::error(cx, t("dialogs.listen_together.err_enter_name")),
            }
        });
        let name = div().w(px(192.)).child(
            Input::new(&self.display_name).rounded(theme::radius_4xl()).disabled(always_hosts),
        );
        let auto_admit = rows::switch("always-host-auto-admit", auto_admits, |on, _, cx| {
            SetFlag::AutoAdmit(on).save(cx);
        });
        Section::fork(
            "listen_along.section",
            vec![
                Row::fork("listen_along.always_host", "listen_along.always_host_hint")
                    .wide_desc()
                    .control(always_host),
                Row::new("dialogs.listen_together.your_name").control(name),
                Row::new("dialogs.listen_together.auto_admit")
                    .desc(ft("listen_along.auto_admit_hint"))
                    .wide_desc()
                    .control(auto_admit),
            ],
        )
    }
}
