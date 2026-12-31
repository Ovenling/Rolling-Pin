//! Native Windows transfers. File decoding lives in rolling-pin-image.
mod clipboard;
mod files;

pub(super) use clipboard::{clipboard, copy};
pub(super) use files::{drag, release_drag, save};
pub(super) use rolling_pin_image::{Bitmap, MAX_INPUT_BYTES, decode, write_png};
