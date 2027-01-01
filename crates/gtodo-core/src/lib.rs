//! gtodo-md の中核。CLI と TUI が共有する、Neovim に依存しない部分を持つ。
//!
//! データ形式は Neovim プラグイン [gtodo-md.nvim] と互換であり、同じ `data_dir` を
//! 同時に共有できることを前提とする。
//!
//! [gtodo-md.nvim]: https://github.com/Nepenthes-1123/gtodo-md.nvim

pub mod atomic;
pub mod config;
pub mod daily;
pub mod date;
pub mod document;
pub mod guard;
pub mod input;
pub mod key;
pub mod lock;
pub mod logic;
mod lua_compat;
pub mod ops;
pub mod project;
pub mod recurring;
pub mod search;
pub mod sections;
pub mod settings;
pub mod split;
pub mod state;
pub mod store;
pub mod task;
pub mod template;
pub mod undo;
pub mod view;
mod vim_class;
