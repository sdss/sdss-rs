//! Checks if sky positions are valid skies, using a mask computed with `sdss-skies mask`.
//!
//! [`SkyMask`] opens a mask file and looks up positions in it, reading only the chunks of
//! the mask that contain them. This library only reads masks; they are computed with the
//! `sdss-skies` command-line tool.

mod sky_mask;

pub use sky_mask::SkyMask;
