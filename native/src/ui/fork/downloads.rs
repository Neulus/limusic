//! Fork: placeholder for the downloads port; replaced by the port.

use std::sync::Arc;

use gpui::{div, Context, IntoElement, Render, Window};
use limusic_core::state::AppState;

pub struct SettingsPage {
    _state: Arc<AppState>,
}

impl SettingsPage {
    pub fn new(state: Arc<AppState>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { _state: state }
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
