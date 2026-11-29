//! Channel category path: the sidebar list, channel switching, sort/filter
//! cycling and the first grid load. Shared state stays in `super`.

mod handlers;
mod initial_load;
mod predicates;
mod worker;

pub(super) use handlers::{
    install_channel_category_handlers, install_channel_sort_handlers,
    install_channel_switch_handler,
};
pub(super) use initial_load::install_channel_initial_load;
pub(super) use worker::run_channel_category_worker;
