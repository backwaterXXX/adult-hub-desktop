use crate::MainWindow;
use crate::context::AppContext;
use adult_hub_client::ResolverError;

mod browse;
mod search;

use browse::{
    ChannelHandlerState, install_channel_browse_handlers, install_channel_category_handlers,
    install_channel_initial_load, install_channel_sort_handlers, install_channel_switch_handler,
};
use search::install_channel_search_handler;

fn resolver_error_summary(error: &ResolverError) -> String {
    match error {
        ResolverError::Http(error) if error.is_timeout() => "request timed out".into(),
        ResolverError::Http(error) if error.is_connect() => "could not reach the Resolver".into(),
        ResolverError::Http(error) => error
            .status()
            .map(|status| format!("Resolver returned HTTP {}", status.as_u16()))
            .unwrap_or_else(|| "network request failed".into()),
        ResolverError::Serialization(_) => "Resolver returned an invalid response".into(),
        ResolverError::Auth(code) => format!("Resolver rejected authorization (HTTP {code})"),
        ResolverError::NotFound => "Resolver endpoint was not found (HTTP 404)".into(),
        ResolverError::Conflict => "Resolver could not complete the request (HTTP 409)".into(),
        ResolverError::Status(code, _) => format!("Resolver returned HTTP {code}"),
        ResolverError::Api(_) => "Resolver rejected the request".into(),
    }
}

fn resolver_error_kind(error: &ResolverError) -> &'static str {
    match error {
        ResolverError::Auth(403) | ResolverError::Status(403, _) => "access-denied",
        ResolverError::Http(error)
            if error.status().is_some_and(|status| status.as_u16() == 403) =>
        {
            "access-denied"
        }
        ResolverError::Http(error) if error.is_timeout() || error.is_connect() => "offline",
        _ => "error",
    }
}

pub fn install_stage8_handlers(ui: &MainWindow, ctx: &AppContext) {
    let state = ChannelHandlerState::new(ctx);
    ui.set_channel_sort_mode(state.saved_sort_mode as i32);
    ui.set_channel_duration_filter(0);

    install_channel_category_handlers(ui, &state);
    install_channel_switch_handler(ui, &state);
    install_channel_sort_handlers(ui, &state);
    install_channel_browse_handlers(ui, &state);
    install_channel_search_handler(ui, &state);
    install_channel_initial_load(ui, &state);
}
