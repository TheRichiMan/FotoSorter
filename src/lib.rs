pub mod albums;
pub mod cleaner;
pub mod duplicates;
pub mod geocoder;
pub mod gui;
pub mod metadata;
pub mod smart_features;
pub mod sorter;
pub mod viewer;
pub mod wic_win32;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
