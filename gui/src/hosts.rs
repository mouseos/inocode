//! The machines whose inocode-server the window can work with (docs/evidence/remote-client.md).

use crate::*;

pub(crate) fn install(app: &AppWindow) {
    let weak = app.as_weak();
    app.global::<HostState>().on_open_menu(move |_, _| {
        if let Some(app) = weak.upgrade() {
            app.global::<AppState>().invoke_switch_transport();
        }
    });
}
