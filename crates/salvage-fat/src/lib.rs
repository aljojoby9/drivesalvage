//! Read-only FAT12/16/32 and exFAT readers for DriveSalvage.
//!
//! Both readers walk the whole volume in `open()` and keep a flat entry list. They
//! tolerate damage (bad boot sectors, damaged FATs, loops, garbage directories) and
//! never write to the source.

mod bpb;
mod dir;
mod dirimage;
mod exfat;
mod fat;
mod flat;
mod lost_high;
mod table;
mod util;

pub use exfat::ExFatReader;
pub use fat::FatReader;
