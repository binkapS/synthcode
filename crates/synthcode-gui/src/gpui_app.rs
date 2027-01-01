//! Native desktop workbench rendered with `gpui-kit` (`gpui` + `gpui-base` + `gpui-component`).

use crate::GuiWorkbenchState;
use gpui_kit::{component::label::Label, *};

pub struct WorkbenchView {
    pub state: GuiWorkbenchState,
}

impl WorkbenchView {
    pub fn new(state: GuiWorkbenchState) -> Self {
        Self { state }
    }
}

impl Render for WorkbenchView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let header = format!(
            "synthcode | {} | {}:{} | voice: {} | stt: {}",
            self.state.workspace,
            self.state.provider,
            self.state.model,
            self.state.active_voice,
            self.state.stt_model
        );
        let body = if self.state.timeline.is_empty() {
            "Ready.".to_string()
        } else {
            self.state.timeline.join("\n")
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .p_4()
            .gap_3()
            .child(Label::new(header))
            .child(Label::new(body))
    }
}

/// Opens the native `gpui-kit` desktop workbench window.
pub fn launch_workbench(state: GuiWorkbenchState) {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let initial = state.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| WorkbenchView::new(initial))
            })
            .detach_and_log_err(cx);
        });
}
