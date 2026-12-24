//! Deduper core: scanning, exact and similar duplicate detection, keeper rules,
//! validated action plans, and a journalled executor with undo.
pub mod cache;
pub mod category;
pub mod cloud;
pub mod engine;
pub mod exact;
pub mod exec;
pub mod filepath;
pub mod model;
pub mod paths;
pub mod plan;
pub mod report;
pub mod rules;
pub mod saved;
pub mod scan;
pub mod similar;
pub mod sys;
pub mod tidy;
pub mod trash;

pub use filepath::FilePath;
pub use model::*;
