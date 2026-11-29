// SPDX-License-Identifier: GPL-3.0-or-later
//! Printing one photo (spec 4.3, AT-12; the maintainer's decisions, 2026-11-26): the system print dialog,
//! already turned to match the photo, then the photo fitted and centred in the printable area
//! of the chosen printer and paper. Windows only for now; macOS and Linux come later.
//!
//! Blocks while the dialog is open and the page is sent: call from a worker thread.

/// What happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Printed {
    /// Sent to the printer.
    Done,
    /// The user cancelled the dialog.
    Cancelled,
}

/// Whether this system can print yet.
pub const PRINTING_SUPPORTED: bool = cfg!(windows);

/// Shows the print dialog over `owner` (a Windows `HWND`) and prints `rgba` (8-bit sRGB,
/// `width` × `height`, no transparency) as one page. `landscape` sets the dialog's starting
/// orientation.
pub fn print_photo(
    owner: Option<isize>,
    rgba: &[u8],
    width: u32,
    height: u32,
    landscape: bool,
    document_name: &str,
) -> Result<Printed, String> {
    imp::print(owner, rgba, width, height, landscape, document_name)
}

/// `width` × `height` fitted inside `box_w` × `box_h` printer dots, keeping the photo's shape on
/// paper when the printer's dots are not square (`dpi_x`, `dpi_y`). Returns x, y, w, h.
pub fn place(
    width: u32,
    height: u32,
    box_w: i32,
    box_h: i32,
    dpi_x: i32,
    dpi_y: i32,
) -> (i32, i32, i32, i32) {
    // Work in inches, so non-square dots keep the shape.
    let (bw, bh) = (f64::from(box_w) / f64::from(dpi_x), f64::from(box_h) / f64::from(dpi_y));
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = (bw / w).min(bh / h);
    let (wi, hi) = (w * scale, h * scale);
    let (wd, hd) = ((wi * f64::from(dpi_x)).round(), (hi * f64::from(dpi_y)).round());
    let x = ((f64::from(box_w) - wd) / 2.0).round();
    let y = ((f64::from(box_h) - hd) / 2.0).round();
    (x as i32, y as i32, wd as i32, hd as i32)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DEVMODEW, DIB_RGB_COLORS, DM_ORIENTATION,
        DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT, DeleteDC, GetDeviceCaps, HALFTONE, HORZRES,
        LOGPIXELSX, LOGPIXELSY, SRCCOPY, SetBrushOrgEx, SetStretchBltMode, StretchDIBits, VERTRES,
    };
    use windows::Win32::Storage::Xps::{DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, PD_NOPAGENUMS, PD_NOSELECTION, PD_RETURNDC, PD_RETURNDEFAULT,
        PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGW, PrintDlgW,
    };
    use windows::core::{HSTRING, PCWSTR};

    fn free(h: HGLOBAL) {
        if !h.is_invalid() {
            // SAFETY: `h` was allocated by PrintDlgW for us to free, and is not used after.
            let _ = unsafe { GlobalFree(Some(h)) };
        }
    }

    pub fn print(
        owner: Option<isize>,
        rgba: &[u8],
        width: u32,
        height: u32,
        landscape: bool,
        document_name: &str,
    ) -> Result<Printed, String> {
        let mut pd = PRINTDLGW {
            lStructSize: std::mem::size_of::<PRINTDLGW>() as u32,
            hwndOwner: HWND(owner.unwrap_or(0) as *mut _),
            Flags: PD_RETURNDEFAULT,
            ..Default::default()
        };
        // First the default printer's settings, without showing anything, to set the
        // orientation the dialog starts with.
        // SAFETY: `pd` is a correctly sized PRINTDLGW; Windows fills in its handles.
        if unsafe { PrintDlgW(&mut pd) }.as_bool() && !pd.hDevMode.is_invalid() {
            // SAFETY: hDevMode holds a DEVMODEW allocated by PrintDlgW; it is locked while
            // changed and unlocked straight after.
            unsafe {
                let mode = GlobalLock(pd.hDevMode).cast::<DEVMODEW>();
                if !mode.is_null() {
                    (*mode).Anonymous1.Anonymous1.dmOrientation =
                        if landscape { DMORIENT_LANDSCAPE } else { DMORIENT_PORTRAIT } as i16;
                    (*mode).dmFields |= DM_ORIENTATION;
                    let _ = GlobalUnlock(pd.hDevMode);
                }
            }
        }
        pd.Flags = PD_RETURNDC | PD_NOPAGENUMS | PD_NOSELECTION | PD_USEDEVMODECOPIESANDCOLLATE;
        // SAFETY: as above; the dialog is modal to `owner`.
        let chosen = unsafe { PrintDlgW(&mut pd) }.as_bool();
        free(pd.hDevNames);
        free(pd.hDevMode);
        if !chosen {
            // SAFETY: only reads the error of the dialog just closed.
            let error = unsafe { CommDlgExtendedError() };
            return if error.0 == 0 {
                Ok(Printed::Cancelled)
            } else {
                Err(format!("print dialog error {:#x}", error.0))
            };
        }
        let hdc = pd.hDC;
        let result = (|| {
            // The printable area in printer dots, and dots per inch.
            // SAFETY: `hdc` is the printer device context PrintDlgW returned.
            let (box_w, box_h, dpi_x, dpi_y) = unsafe {
                (
                    GetDeviceCaps(Some(hdc), HORZRES),
                    GetDeviceCaps(Some(hdc), VERTRES),
                    GetDeviceCaps(Some(hdc), LOGPIXELSX),
                    GetDeviceCaps(Some(hdc), LOGPIXELSY),
                )
            };
            if box_w <= 0 || box_h <= 0 || dpi_x <= 0 || dpi_y <= 0 {
                return Err("the printer reported no printable area".to_owned());
            }
            let (x, y, w, h) = place(width, height, box_w, box_h, dpi_x, dpi_y);
            // GDI wants blue, green, red order.
            let bgra: Vec<u8> =
                rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 0]).collect();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // top row first
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let name = HSTRING::from(document_name);
            let doc = DOCINFOW {
                cbSize: std::mem::size_of::<DOCINFOW>() as i32,
                lpszDocName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            // SAFETY: `doc` and `name` outlive the call.
            if unsafe { StartDocW(hdc, &doc) } <= 0 {
                return Err("the printer did not start the document".to_owned());
            }
            // SAFETY: a document has been started on `hdc`; `bgra` holds width × height
            // 32-bit pixels as `info` describes, and outlives the call.
            let drawn = unsafe {
                StartPage(hdc);
                SetStretchBltMode(hdc, HALFTONE);
                let _ = SetBrushOrgEx(hdc, 0, 0, None);
                let lines = StretchDIBits(
                    hdc,
                    x,
                    y,
                    w,
                    h,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    Some(bgra.as_ptr().cast()),
                    &info,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                EndPage(hdc);
                EndDoc(hdc);
                lines
            };
            if drawn == 0 {
                return Err("the photo could not be sent to the printer".to_owned());
            }
            Ok(Printed::Done)
        })();
        // SAFETY: `hdc` came from PrintDlgW and is not used after this.
        let _ = unsafe { DeleteDC(hdc) };
        result
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn print(
        _: Option<isize>,
        _: &[u8],
        _: u32,
        _: u32,
        _: bool,
        _: &str,
    ) -> Result<Printed, String> {
        Err("printing is not available on this system yet".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_fit_and_centre_in_the_printable_area() {
        // A 3:2 landscape photo on landscape A4 at 600 dpi (about 6,800 × 4,800 dots printable).
        let (x, y, w, h) = place(6000, 4000, 6800, 4800, 600, 600);
        assert_eq!((w, h), (6800, 4533));
        assert_eq!((x, y), (0, 134));
        // Non-square dots (600 × 300 dpi): the shape on paper stays 3:2.
        let (_, _, w, h) = place(6000, 4000, 6800, 2400, 600, 300);
        let (wi, hi) = (f64::from(w) / 600.0, f64::from(h) / 300.0);
        assert!((wi / hi - 1.5).abs() < 0.01, "{wi} × {hi} inches");
        // A portrait photo on a landscape area: height-limited, centred across.
        let (x, _, w, h) = place(2000, 3000, 6800, 4800, 600, 600);
        assert_eq!((w, h), (3200, 4800));
        assert_eq!(x, 1800);
    }
}
