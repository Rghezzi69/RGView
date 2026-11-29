// SPDX-License-Identifier: GPL-3.0-or-later
//! Colour values as text for the colour picker (spec 4.3): HEX, RGB and HSL, in the forms CSS
//! and most drawing programs accept. Alpha is shown only when the pixel is not fully opaque.

/// `#RRGGBB`, or `#RRGGBBAA` when not opaque.
pub fn hex([r, g, b, a]: [u8; 4]) -> String {
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

fn alpha_text(a: u8) -> String {
    let v = f64::from(a) / 255.0;
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `rgb(r, g, b)`, or `rgba(r, g, b, a)` with alpha from 0 to 1.
pub fn rgb([r, g, b, a]: [u8; 4]) -> String {
    if a == 255 {
        format!("rgb({r}, {g}, {b})")
    } else {
        format!("rgba({r}, {g}, {b}, {})", alpha_text(a))
    }
}

/// Hue (degrees), saturation and lightness (percent), rounded.
pub fn hsl_values([r, g, b, _]: [u8; 4]) -> (u32, u32, u32) {
    let (r, g, b) = (f64::from(r) / 255.0, f64::from(g) / 255.0, f64::from(b) / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0, 0, (l * 100.0).round() as u32);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    ((h.round() as u32) % 360, (s * 100.0).round() as u32, (l * 100.0).round() as u32)
}

/// `hsl(h, s%, l%)`, or `hsla(…, a)` when not opaque.
pub fn hsl(px: [u8; 4]) -> String {
    let (h, s, l) = hsl_values(px);
    if px[3] == 255 {
        format!("hsl({h}, {s}%, {l}%)")
    } else {
        format!("hsla({h}, {s}%, {l}%, {})", alpha_text(px[3]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_colours() {
        assert_eq!(hex([255, 128, 0, 255]), "#FF8000");
        assert_eq!(rgb([255, 128, 0, 255]), "rgb(255, 128, 0)");
        assert_eq!(hsl([255, 0, 0, 255]), "hsl(0, 100%, 50%)");
        assert_eq!(hsl([0, 255, 0, 255]), "hsl(120, 100%, 50%)");
        assert_eq!(hsl([0, 0, 255, 255]), "hsl(240, 100%, 50%)");
        assert_eq!(hsl([128, 128, 128, 255]), "hsl(0, 0%, 50%)");
        assert_eq!(hsl([255, 255, 255, 255]), "hsl(0, 0%, 100%)");
        assert_eq!(hsl_values([51, 102, 153, 255]), (210, 50, 40));
        assert_eq!(hsl_values([255, 0, 128, 255]), (330, 100, 50));
    }

    #[test]
    fn transparency_is_shown_only_when_present() {
        assert_eq!(hex([1, 2, 3, 128]), "#01020380");
        assert_eq!(rgb([1, 2, 3, 128]), "rgba(1, 2, 3, 0.5)");
        assert_eq!(rgb([1, 2, 3, 0]), "rgba(1, 2, 3, 0)");
        assert_eq!(hsl([0, 0, 0, 51]), "hsla(0, 0%, 0%, 0.2)");
    }
}
