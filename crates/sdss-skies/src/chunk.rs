//! Chunks: the HEALPix cells at `chunk_order` in which the sky is processed, each with a
//! bitmap of its child pixels at the order of the mask or of the sky candidates.

use cdshealpix::{haversine_dist, nested};

use crate::catalogue::Exclusion;
use crate::config::PixelRule;

/// Arcsec per radian.
pub const ARCSEC_PER_RAD: f64 = 180.0 * 3600.0 / std::f64::consts::PI;

/// Extra depth of the cone coverage with [`PixelRule::Overlap`], to reduce the pixels
/// included that do not overlap the disc (as `fact=4` in `healpy.query_disc`).
const OVERLAP_DELTA_DEPTH: u8 = 2;

/// Factor applied to the largest centre-to-vertex distance of a cell to get the radius of
/// a cone that contains all of it (the cell edges are not great circles).
const CONE_PADDING: f64 = 1.1;

/// A chunk of the mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    /// NESTED index of the chunk at `chunk_order`.
    pub index: u64,
    pub chunk_order: u8,
    /// Order of the pixels of the mask.
    pub order: u8,
}

impl Chunk {
    pub fn new(index: u64, chunk_order: u8, order: u8) -> Self {
        debug_assert!(chunk_order <= order);
        Self {
            index,
            chunk_order,
            order,
        }
    }

    /// Number of chunks over the whole sky.
    pub fn count(chunk_order: u8) -> u64 {
        nested::n_hash(chunk_order)
    }

    /// Bits between the index of a pixel and that of its chunk.
    fn shift(&self) -> u32 {
        2 * u32::from(self.order - self.chunk_order)
    }

    /// Number of mask pixels in the chunk.
    pub fn n_pixels(&self) -> u64 {
        1 << self.shift()
    }

    /// NESTED index of the first mask pixel in the chunk.
    pub fn first_pixel(&self) -> u64 {
        self.index << self.shift()
    }

    /// A cone that contains the chunk: centre longitude and latitude, and radius, all in
    /// radians.
    pub fn cone(&self) -> (f64, f64, f64) {
        let (lon, lat) = nested::center(self.chunk_order, self.index);
        let radius = nested::vertices(self.chunk_order, self.index)
            .iter()
            .map(|&(vlon, vlat)| haversine_dist(lon, lat, vlon, vlat))
            .fold(0.0, f64::max);
        (lon, lat, radius * CONE_PADDING)
    }

    /// The mask of the chunk: a bit per pixel, set if the pixel is not excluded by any
    /// source, following `rule`.
    pub fn mask<'a>(
        &self,
        exclusions: impl IntoIterator<Item = &'a Exclusion>,
        rule: PixelRule,
    ) -> Bitmap {
        match rule {
            PixelRule::Centre => self.mask_centre(exclusions),
            PixelRule::Overlap => self.mask_overlap(exclusions),
        }
    }

    /// The mask with [`PixelRule::Overlap`]: the pixel that contains each source, and the
    /// pixels that overlap the exclusion disc of each bright source, are not valid. The
    /// coverage of the disc is approximate, so a few pixels near its edge that do not
    /// overlap it may be excluded too.
    fn mask_overlap<'a>(&self, exclusions: impl IntoIterator<Item = &'a Exclusion>) -> Bitmap {
        let mut bitmap = Bitmap::full(self.n_pixels());
        let (lon, lat, radius) = self.cone();
        let first = self.first_pixel();
        let shift = self.shift();
        let delta_depth = OVERLAP_DELTA_DEPTH.min(cdshealpix::DEPTH_MAX - self.order);

        for exclusion in exclusions {
            let pixel = nested::hash(self.order, exclusion.lon, exclusion.lat);
            if pixel >> shift == self.index {
                bitmap.clear(pixel - first);
            }
            let disc = exclusion.radius / ARCSEC_PER_RAD;
            if !exclusion.bright
                || disc <= 0.0
                || haversine_dist(lon, lat, exclusion.lon, exclusion.lat) > radius + disc
            {
                continue;
            }
            let coverage = nested::cone_coverage_approx_custom(
                self.order,
                delta_depth,
                exclusion.lon,
                exclusion.lat,
                disc,
            );
            for pixel in coverage.flat_iter() {
                if pixel >> shift == self.index {
                    bitmap.clear(pixel - first);
                }
            }
        }

        bitmap
    }

    /// The mask with [`PixelRule::Centre`]: a pixel is not valid if its centre is within
    /// any of the exclusion discs.
    fn mask_centre<'a>(&self, exclusions: impl IntoIterator<Item = &'a Exclusion>) -> Bitmap {
        let mut bitmap = Bitmap::full(self.n_pixels());
        let (lon, lat, radius) = self.cone();
        let first = self.first_pixel();
        let shift = self.shift();

        for exclusion in exclusions {
            let disc = exclusion.radius / ARCSEC_PER_RAD;
            if disc <= 0.0 || haversine_dist(lon, lat, exclusion.lon, exclusion.lat) > radius + disc
            {
                continue;
            }
            // The approximate coverage includes every pixel that overlaps the disc;
            // keep those whose centre is in it. (cone_coverage_centers can include
            // pixels whose centre is up to a pixel outside the disc.)
            let coverage =
                nested::cone_coverage_approx(self.order, exclusion.lon, exclusion.lat, disc);
            for pixel in coverage.flat_iter() {
                if pixel >> shift != self.index {
                    continue;
                }
                let (plon, plat) = nested::center(self.order, pixel);
                if haversine_dist(plon, plat, exclusion.lon, exclusion.lat) <= disc {
                    bitmap.clear(pixel - first);
                }
            }
        }

        bitmap
    }
}

/// A bitmap, least significant bit first (as `numpy.unpackbits(..., bitorder="little")`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    bytes: Vec<u8>,
    len: u64,
}

impl Bitmap {
    /// A bitmap of `len` bits, all set. The unused bits of the last byte are not set.
    pub fn full(len: u64) -> Self {
        let n_bytes = len.div_ceil(8) as usize;
        let mut bytes = vec![0xff; n_bytes];
        let rest = len % 8;
        if rest != 0 {
            bytes[n_bytes - 1] = (1u8 << rest) - 1;
        }
        Self { bytes, len }
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn get(&self, bit: u64) -> bool {
        self.bytes[(bit / 8) as usize] & (1 << (bit % 8)) != 0
    }

    pub fn clear(&mut self, bit: u64) {
        debug_assert!(bit < self.len);
        self.bytes[(bit / 8) as usize] &= !(1 << (bit % 8));
    }

    /// Number of bits set.
    pub fn count_ones(&self) -> u64 {
        self.bytes
            .iter()
            .map(|byte| u64::from(byte.count_ones()))
            .sum()
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap() {
        let mut bitmap = Bitmap::full(11);
        assert_eq!(bitmap.as_bytes(), [0xff, 0b111]);
        assert_eq!(bitmap.count_ones(), 11);
        bitmap.clear(0);
        bitmap.clear(9);
        assert_eq!(bitmap.as_bytes(), [0xfe, 0b101]);
        assert!(!bitmap.get(9) && bitmap.get(10));
        assert_eq!(bitmap.count_ones(), 9);
    }

    #[test]
    fn cone_contains_chunk() {
        for (order, index) in [(0, 4), (3, 100), (6, 10782), (6, 49151)] {
            let chunk = Chunk::new(index, order, order + 4);
            let (lon, lat, radius) = chunk.cone();
            for pixel in chunk.first_pixel()..chunk.first_pixel() + chunk.n_pixels() {
                let (plon, plat) = nested::center(chunk.order, pixel);
                assert!(haversine_dist(lon, lat, plon, plat) <= radius);
            }
        }
    }

    /// The mask matches a brute force check of every pixel centre against every disc.
    #[test]
    fn mask_matches_brute_force() {
        let chunk = Chunk::new(10782, 6, 13);
        let (lon, lat, _) = chunk.cone();
        let mut exclusions = Vec::new();
        // A grid of sources of various sizes, some outside the chunk.
        for i in 0..20 {
            for j in 0..20 {
                exclusions.push(Exclusion {
                    lon: lon + (i as f64 - 10.0) * 0.0015,
                    lat: lat + (j as f64 - 10.0) * 0.0012,
                    radius: 1.0 + ((i * 7 + j * 13) % 60) as f64 * 3.0,
                    bright: true,
                    mag: f64::NAN,
                });
            }
        }

        let bitmap = chunk.mask(&exclusions, PixelRule::Centre);
        let mut n_valid = 0;
        for bit in 0..chunk.n_pixels() {
            let (plon, plat) = nested::center(chunk.order, chunk.first_pixel() + bit);
            let excluded = exclusions
                .iter()
                .any(|e| haversine_dist(plon, plat, e.lon, e.lat) * ARCSEC_PER_RAD <= e.radius);
            if bitmap.get(bit) == excluded {
                let closest = exclusions
                    .iter()
                    .map(|e| haversine_dist(plon, plat, e.lon, e.lat) * ARCSEC_PER_RAD - e.radius)
                    .fold(f64::INFINITY, f64::min);
                panic!("pixel {bit}: excluded={excluded} closest edge distance {closest}");
            }
            n_valid += u64::from(!excluded);
        }
        assert_eq!(bitmap.count_ones(), n_valid);
        assert!(n_valid > 0 && n_valid < chunk.n_pixels());
    }

    /// With the overlap rule, the pixels that contain a source and those whose centre is in
    /// the disc of a bright source are excluded; the others excluded can overlap the disc
    /// of a bright source (their centre is within the disc radius plus the distance from
    /// the centre to their farthest vertex). Faint sources only exclude their pixel.
    #[test]
    fn overlap_rule() {
        let chunk = Chunk::new(10782, 6, 13);
        let (lon, lat, _) = chunk.cone();
        let mut exclusions = Vec::new();
        for i in 0..30 {
            for j in 0..30 {
                let bright = (i + j) % 4 == 0;
                exclusions.push(Exclusion {
                    lon: lon + (i as f64 - 15.0) * 0.0011 + j as f64 * 1e-5,
                    lat: lat + (j as f64 - 15.0) * 0.0009,
                    radius: if bright {
                        5.0 + ((i * 7 + j * 13) % 20) as f64 * 3.0
                    } else {
                        1.0
                    },
                    bright,
                    mag: f64::NAN,
                });
            }
        }

        let bitmap = chunk.mask(&exclusions, PixelRule::Overlap);
        let mut n_excluded = 0;
        for bit in 0..chunk.n_pixels() {
            let pixel = chunk.first_pixel() + bit;
            let (plon, plat) = nested::center(chunk.order, pixel);
            let contains = exclusions
                .iter()
                .any(|e| nested::hash(chunk.order, e.lon, e.lat) == pixel);
            let distance =
                |e: &Exclusion| haversine_dist(plon, plat, e.lon, e.lat) * ARCSEC_PER_RAD;
            let centre_in_disc = exclusions
                .iter()
                .any(|e| e.bright && distance(e) <= e.radius);
            let vertex = nested::vertices(chunk.order, pixel)
                .iter()
                .map(|&(vlon, vlat)| haversine_dist(plon, plat, vlon, vlat) * ARCSEC_PER_RAD)
                .fold(0.0, f64::max);
            let near_disc = exclusions
                .iter()
                .any(|e| e.bright && distance(e) <= e.radius + vertex);
            if contains || centre_in_disc {
                assert!(!bitmap.get(bit), "pixel {bit} should be excluded");
            }
            if !bitmap.get(bit) {
                assert!(contains || near_disc, "pixel {bit} excluded");
                n_excluded += 1;
            }
        }
        assert!(n_excluded > 0 && n_excluded < chunk.n_pixels());

        // Faint sources do not exclude the pixels around theirs.
        let faint: Vec<Exclusion> = exclusions.iter().filter(|e| !e.bright).copied().collect();
        let bitmap = chunk.mask(&faint, PixelRule::Overlap);
        let pixels: std::collections::HashSet<u64> = faint
            .iter()
            .map(|e| nested::hash(chunk.order, e.lon, e.lat))
            .filter(|pixel| pixel >> chunk.shift() == chunk.index)
            .collect();
        assert_eq!(
            chunk.n_pixels() - bitmap.count_ones(),
            pixels.len() as u64
        );
    }

    #[test]
    fn single_pixel_chunk() {
        let chunk = Chunk::new(5, 2, 2);
        let (lon, lat) = nested::center(2, 5);
        let empty: Vec<Exclusion> = Vec::new();
        assert_eq!(
            chunk.mask(&empty, PixelRule::Centre).as_bytes(),
            [1]
        );
        assert_eq!(
            chunk.mask(&empty, PixelRule::Overlap).as_bytes(),
            [1]
        );
        let exclusion = Exclusion {
            lon,
            lat,
            radius: 1.0,
            bright: false,
            mag: f64::NAN,
        };
        assert_eq!(
            chunk.mask(&[exclusion], PixelRule::Centre).as_bytes(),
            [0]
        );
        assert_eq!(
            chunk.mask(&[exclusion], PixelRule::Overlap).as_bytes(),
            [0]
        );
    }
}
