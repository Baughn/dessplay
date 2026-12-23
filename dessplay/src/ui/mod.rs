//! The terminal UI: tui-realm components over a pure state->props
//! mapping. See docs/ui-architecture.md.

pub mod app;
pub(crate) mod cells;
pub mod commands;
pub mod components;
pub mod delivery;
pub mod factory_view;
pub mod houseguest;
pub mod layout;
pub mod modals;
pub mod msg;
pub mod props;
pub mod shell;
mod speaker_colors;
pub mod theme;
pub mod tv_feed;
pub mod widgets;
