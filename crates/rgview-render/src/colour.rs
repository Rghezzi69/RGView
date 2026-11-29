// SPDX-License-Identifier: GPL-3.0-or-later
//! Colour management with Little CMS (spec 3.2, AT-04): pixels are converted from the image's
//! embedded ICC profile (sRGB if it has none) to the display's profile (sRGB on macOS and
//! Linux for now). Conversion uses the relative colorimetric intent with black point
//! compensation, the usual choice of photo editors.

use std::sync::Arc;

use lcms2::{
    ColorSpaceSignature, Flags, InfoType, Intent, Locale, PixelFormat, Profile, Transform,
};
use rgview_codecs::DecodedImage;

/// Pixels per parallel chunk.
const CHUNK_PIXELS: usize = 256 * 1024;

/// Where images are converted to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ColourTarget {
    /// Colour management off: pixels are shown as stored.
    Off,
    /// Convert to sRGB (the display has no profile, or it is sRGB).
    #[default]
    Srgb,
    /// Convert to this display profile.
    Display(Arc<Vec<u8>>),
}

impl ColourTarget {
    /// The target for a display profile read from the OS. A profile that is sRGB, or that Little
    /// CMS cannot use as an RGB output, counts as sRGB, which avoids converting every image.
    pub fn for_display(profile: Option<Vec<u8>>) -> ColourTarget {
        let Some(bytes) = profile else { return ColourTarget::Srgb };
        match Profile::new_icc(&bytes) {
            Ok(p) if p.color_space() == ColorSpaceSignature::RgbData => {
                let name = description(&p);
                if is_srgb_name(&name) {
                    log::info!("display profile {name:?} is sRGB");
                    ColourTarget::Srgb
                } else {
                    log::info!("display profile {name:?}");
                    ColourTarget::Display(Arc::new(bytes))
                }
            }
            Ok(_) => {
                log::warn!("display profile is not RGB; using sRGB");
                ColourTarget::Srgb
            }
            Err(e) => {
                log::warn!("display profile unreadable ({e}); using sRGB");
                ColourTarget::Srgb
            }
        }
    }
}

fn description(p: &Profile) -> String {
    p.info(InfoType::Description, Locale::none()).unwrap_or_default()
}

fn is_srgb_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("srgb") && !n.contains("linear") && !n.contains("scrgb")
}

/// What [`convert`] did, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Converted {
    /// Nothing to do: off, or both sides sRGB.
    Unchanged,
    /// The image's profile cannot be used (damaged, or not RGB); shown as stored.
    Skipped,
    Converted,
}

/// A prepared conversion from one image profile to the target, reusable for every frame.
pub struct Conversion {
    transform: Transform<[u8; 4], [u8; 4], lcms2::GlobalContext, lcms2::DisallowCache>,
}

impl Conversion {
    /// Prepares the conversion for an image with `source` profile (`None`: sRGB).
    pub fn new(
        source: Option<&[u8]>,
        target: &ColourTarget,
    ) -> Result<Option<Conversion>, Converted> {
        let display = match target {
            ColourTarget::Off => return Err(Converted::Unchanged),
            ColourTarget::Srgb => None,
            ColourTarget::Display(bytes) => Some(bytes.as_slice()),
        };
        let input = match source {
            None if display.is_none() => return Err(Converted::Unchanged),
            None => Profile::new_srgb(),
            Some(bytes) => match Profile::new_icc(bytes) {
                Ok(p) if p.color_space() != ColorSpaceSignature::RgbData => {
                    // Grey or CMYK profiles do not fit the RGB pixels the decoders produce.
                    log::debug!("image profile is not RGB; not converted");
                    return Err(Converted::Skipped);
                }
                Ok(p) if display.is_none() && is_srgb_name(&description(&p)) => {
                    return Err(Converted::Unchanged);
                }
                Ok(p) => p,
                Err(e) => {
                    log::warn!("image profile unreadable ({e}); not converted");
                    return Err(Converted::Skipped);
                }
            },
        };
        let output = match display {
            Some(bytes) => Profile::new_icc(bytes).map_err(|_| Converted::Skipped)?,
            None => Profile::new_srgb(),
        };
        let transform = Transform::new_flags_context(
            lcms2::GlobalContext::new(),
            &input,
            PixelFormat::RGBA_8,
            &output,
            PixelFormat::RGBA_8,
            Intent::RelativeColorimetric,
            Flags::BLACKPOINT_COMPENSATION | Flags::NO_CACHE,
        )
        .map_err(|e| {
            log::warn!("no colour transform ({e}); not converted");
            Converted::Skipped
        })?;
        Ok(Some(Conversion { transform }))
    }

    /// Converts the pixels in place, on every core for large images. Alpha is left as it is.
    pub fn apply(&self, image: &mut DecodedImage) {
        let pixels = image.pixels.as_chunks_mut::<4>().0;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        if threads == 1 || pixels.len() <= CHUNK_PIXELS {
            self.transform.transform_in_place(pixels);
            return;
        }
        let chunk = pixels.len().div_ceil(threads).max(CHUNK_PIXELS);
        std::thread::scope(|scope| {
            for part in pixels.chunks_mut(chunk) {
                scope.spawn(|| self.transform.transform_in_place(part));
            }
        });
    }
}

/// Converts one image; see [`Conversion::new`].
pub fn convert(
    image: &mut DecodedImage,
    source: Option<&[u8]>,
    target: &ColourTarget,
) -> Converted {
    match Conversion::new(source, target) {
        Ok(Some(c)) => {
            c.apply(image);
            Converted::Converted
        }
        Ok(None) => Converted::Unchanged,
        Err(outcome) => outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcms2::{CIExyY, CIExyYTRIPLE, ToneCurve};

    /// An Adobe RGB (1998) profile built from its published primaries.
    pub(crate) fn adobe_rgb() -> Vec<u8> {
        let white = CIExyY { x: 0.3127, y: 0.3290, Y: 1.0 };
        let primaries = CIExyYTRIPLE {
            Red: CIExyY { x: 0.64, y: 0.33, Y: 1.0 },
            Green: CIExyY { x: 0.21, y: 0.71, Y: 1.0 },
            Blue: CIExyY { x: 0.15, y: 0.06, Y: 1.0 },
        };
        let curve = ToneCurve::new(563.0 / 256.0);
        let p = Profile::new_rgb(&white, &primaries, &[&curve, &curve, &curve]).unwrap();
        p.icc().unwrap()
    }

    fn image(px: [u8; 4]) -> DecodedImage {
        DecodedImage::new(1, 1, px.to_vec())
    }

    #[test]
    fn adobe_rgb_green_becomes_more_saturated_in_srgb_terms() {
        // Adobe RGB's pure green lies outside sRGB: in sRGB it clips to full green, with red
        // pulled to 0. A mid-tone check is more telling: Adobe (100, 150, 100) is a more
        // saturated green than sRGB (100, 150, 100).
        let mut img = image([100, 150, 100, 200]);
        assert_eq!(
            convert(&mut img, Some(&adobe_rgb()), &ColourTarget::Srgb),
            Converted::Converted
        );
        let [r, g, b, a] = img.pixels[..] else { unreachable!() };
        assert!(g > 150 && r < 100 && b < 100, "got {r} {g} {b}");
        assert_eq!(a, 200, "alpha unchanged");
    }

    #[test]
    fn srgb_to_srgb_and_off_do_nothing() {
        let mut img = image([10, 20, 30, 255]);
        assert_eq!(convert(&mut img, None, &ColourTarget::Srgb), Converted::Unchanged);
        assert_eq!(convert(&mut img, Some(&adobe_rgb()), &ColourTarget::Off), Converted::Unchanged);
        let srgb = Profile::new_srgb().icc().unwrap();
        assert_eq!(convert(&mut img, Some(&srgb), &ColourTarget::Srgb), Converted::Unchanged);
        assert_eq!(img.pixels, vec![10, 20, 30, 255]);
    }

    #[test]
    fn untagged_images_are_converted_to_a_wide_display() {
        let target = ColourTarget::for_display(Some(adobe_rgb()));
        assert!(matches!(target, ColourTarget::Display(_)));
        // sRGB red on an Adobe RGB display needs less than full red (the red primaries match,
        // so green and blue stay 0).
        let mut img = image([255, 0, 0, 255]);
        assert_eq!(convert(&mut img, None, &target), Converted::Converted);
        assert!((200..250).contains(&img.pixels[0]) && img.pixels[1] == 0, "{:?}", img.pixels);
    }

    #[test]
    fn srgb_display_profile_is_recognised() {
        let srgb = Profile::new_srgb().icc().unwrap();
        assert_eq!(ColourTarget::for_display(Some(srgb)), ColourTarget::Srgb);
        assert_eq!(ColourTarget::for_display(None), ColourTarget::Srgb);
        assert_eq!(ColourTarget::for_display(Some(vec![1, 2, 3])), ColourTarget::Srgb);
    }

    #[test]
    fn damaged_profiles_leave_pixels_alone() {
        let mut img = image([1, 2, 3, 4]);
        assert_eq!(convert(&mut img, Some(&[0u8; 50]), &ColourTarget::Srgb), Converted::Skipped);
        assert_eq!(img.pixels, vec![1, 2, 3, 4]);
    }

    #[test]
    fn large_images_convert_the_same_in_parallel() {
        let n = CHUNK_PIXELS * 3 + 5;
        let pixels: Vec<u8> = (0..n * 4).map(|i| (i * 31 % 256) as u8).collect();
        let mut big = DecodedImage::new(n as u32, 1, pixels.clone());
        let c = Conversion::new(Some(&adobe_rgb()), &ColourTarget::Srgb).unwrap().unwrap();
        c.apply(&mut big);
        // Compare a few pixels with converting them one at a time.
        for i in [0, CHUNK_PIXELS, n - 1] {
            let mut one = DecodedImage::new(1, 1, pixels[i * 4..i * 4 + 4].to_vec());
            c.apply(&mut one);
            assert_eq!(&big.pixels[i * 4..i * 4 + 4], &one.pixels[..]);
        }
    }
}
