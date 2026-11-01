//! Kitty graphics replay.
//!
//! libghostty-vt's snapshot format (v1) does not carry Kitty image payloads,
//! and the VT formatter does not emit them. To keep images across snapshots we
//! re-transmit every image that has a placement on the active screen and
//! re-place it at its current viewport cell. Placements scrolled out of the
//! viewport and images on the inactive screen are not replayed.

use crate::{ffi, get_raw};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::mem::{size_of, zeroed};
use std::ptr;

struct Placement {
    image_id: u32,
    placement_id: u32,
    is_virtual: bool,
    z: i32,
    x_off: u32,
    y_off: u32,
    src: [u32; 4],
    cols: u32,
    rows: u32,
    vcol: i32,
    vrow: i32,
    visible: bool,
}

/// VT bytes that re-create the active screen's Kitty images and placements.
/// Ends with an absolute CUP back to `cursor` when anything was placed.
/// Returns empty when there are no images.
pub(crate) fn replay(raw: ffi::GhosttyTerminal, cursor: (u16, u16)) -> Vec<u8> {
    let mut out = Vec::new();
    unsafe {
        let Some(g) = get_raw::<ffi::GhosttyKittyGraphics>(raw, ffi::GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS) else {
            return out;
        };
        if g.is_null() {
            return out;
        }
        let mut it: ffi::GhosttyKittyGraphicsPlacementIterator = ptr::null_mut();
        if ffi::ghostty_kitty_graphics_placement_iterator_new(ptr::null(), &mut it) != ffi::GHOSTTY_SUCCESS {
            return out;
        }
        let mut list = Vec::new();
        if ffi::ghostty_kitty_graphics_get(
            g,
            ffi::GHOSTTY_KITTY_GRAPHICS_DATA_PLACEMENT_ITERATOR,
            &mut it as *mut _ as *mut c_void,
        ) == ffi::GHOSTTY_SUCCESS
        {
            while ffi::ghostty_kitty_graphics_placement_next(it) {
                let u = |d| {
                    let mut v: u32 = 0;
                    ffi::ghostty_kitty_graphics_placement_get(it, d, &mut v as *mut _ as *mut c_void);
                    v
                };
                let mut is_virtual = false;
                ffi::ghostty_kitty_graphics_placement_get(
                    it,
                    ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IS_VIRTUAL,
                    &mut is_virtual as *mut _ as *mut c_void,
                );
                let mut z: i32 = 0;
                ffi::ghostty_kitty_graphics_placement_get(
                    it,
                    ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_Z,
                    &mut z as *mut _ as *mut c_void,
                );
                let image_id = u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_IMAGE_ID);
                let img = ffi::ghostty_kitty_graphics_image(g, image_id);
                let mut info: ffi::GhosttyKittyGraphicsPlacementRenderInfo = zeroed();
                info.size = size_of::<ffi::GhosttyKittyGraphicsPlacementRenderInfo>();
                if !img.is_null() {
                    ffi::ghostty_kitty_graphics_placement_render_info(it, img, raw, &mut info);
                }
                list.push(Placement {
                    image_id,
                    placement_id: u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_PLACEMENT_ID),
                    is_virtual,
                    z,
                    x_off: u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_X_OFFSET),
                    y_off: u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_Y_OFFSET),
                    src: [
                        u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_SOURCE_X),
                        u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_SOURCE_Y),
                        u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_SOURCE_WIDTH),
                        u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_SOURCE_HEIGHT),
                    ],
                    cols: u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_COLUMNS),
                    rows: u(ffi::GHOSTTY_KITTY_GRAPHICS_PLACEMENT_DATA_ROWS),
                    vcol: info.viewport_col,
                    vrow: info.viewport_row,
                    visible: info.viewport_visible,
                });
            }
        }
        ffi::ghostty_kitty_graphics_placement_iterator_free(it);

        let mut sent: Vec<u32> = Vec::new();
        let mut moved = false;
        for p in &list {
            let positioned = !p.is_virtual && p.visible && p.vrow >= 0 && p.vcol >= 0;
            if !p.is_virtual && !positioned {
                continue;
            }
            if !sent.contains(&p.image_id) {
                let img = ffi::ghostty_kitty_graphics_image(g, p.image_id);
                if img.is_null() || !transmit(img, p.image_id, &mut out) {
                    continue;
                }
                sent.push(p.image_id);
            }
            let mut keys = format!("a=p,q=2,i={}", p.image_id);
            if p.placement_id != 0 {
                let _ = write!(keys, ",p={}", p.placement_id);
            }
            if p.is_virtual {
                keys.push_str(",U=1");
            } else {
                keys.push_str(",C=1");
                let _ = write!(out_str(&mut out), "\x1b[{};{}H", p.vrow + 1, p.vcol + 1);
                moved = true;
            }
            for (k, v) in [
                ("X", p.x_off),
                ("Y", p.y_off),
                ("x", p.src[0]),
                ("y", p.src[1]),
                ("w", p.src[2]),
                ("h", p.src[3]),
                ("c", p.cols),
                ("r", p.rows),
            ] {
                if v != 0 {
                    let _ = write!(keys, ",{k}={v}");
                }
            }
            if p.z != 0 {
                let _ = write!(keys, ",z={}", p.z);
            }
            let _ = write!(out_str(&mut out), "\x1b_G{keys}\x1b\\");
        }
        if moved {
            let _ = write!(out_str(&mut out), "\x1b[{};{}H", cursor.1 + 1, cursor.0 + 1);
        }
    }
    out
}

struct OutStr<'a>(&'a mut Vec<u8>);
impl std::fmt::Write for OutStr<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}
fn out_str(v: &mut Vec<u8>) -> OutStr<'_> {
    OutStr(v)
}

/// Emit a chunked `a=t` transmission of the image's decoded pixels.
unsafe fn transmit(img: ffi::GhosttyKittyGraphicsImage, id: u32, out: &mut Vec<u8>) -> bool {
    let u = |d| {
        let mut v: u32 = 0;
        ffi::ghostty_kitty_graphics_image_get(img, d, &mut v as *mut _ as *mut c_void);
        v
    };
    let (w, h) = (u(ffi::GHOSTTY_KITTY_IMAGE_DATA_WIDTH), u(ffi::GHOSTTY_KITTY_IMAGE_DATA_HEIGHT));
    let mut fmt: ffi::GhosttyKittyImageFormat = 0;
    ffi::ghostty_kitty_graphics_image_get(img, ffi::GHOSTTY_KITTY_IMAGE_DATA_FORMAT, &mut fmt as *mut _ as *mut c_void);
    let mut p: *const u8 = ptr::null();
    let mut n: usize = 0;
    if ffi::ghostty_kitty_graphics_image_get(img, ffi::GHOSTTY_KITTY_IMAGE_DATA_DATA_PTR, &mut p as *mut _ as *mut c_void)
        != ffi::GHOSTTY_SUCCESS
        || ffi::ghostty_kitty_graphics_image_get(img, ffi::GHOSTTY_KITTY_IMAGE_DATA_DATA_LEN, &mut n as *mut _ as *mut c_void)
            != ffi::GHOSTTY_SUCCESS
        || p.is_null()
    {
        return false;
    }
    let data = std::slice::from_raw_parts(p, n);
    let (f, pixels): (u32, Vec<u8>) = match fmt {
        ffi::GHOSTTY_KITTY_IMAGE_FORMAT_RGB => (24, data.to_vec()),
        ffi::GHOSTTY_KITTY_IMAGE_FORMAT_RGBA => (32, data.to_vec()),
        ffi::GHOSTTY_KITTY_IMAGE_FORMAT_GRAY => (24, data.iter().flat_map(|&g| [g, g, g]).collect()),
        ffi::GHOSTTY_KITTY_IMAGE_FORMAT_GRAY_ALPHA => {
            (32, data.chunks(2).flat_map(|c| [c[0], c[0], c[0], *c.get(1).unwrap_or(&255)]).collect())
        }
        _ => return false,
    };
    let b64 = base64(&pixels);
    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(4096).collect();
    for (i, c) in chunks.iter().enumerate() {
        let more = if i + 1 < chunks.len() { 1 } else { 0 };
        if i == 0 {
            let _ = write!(out_str(out), "\x1b_Ga=t,q=2,f={f},s={w},v={h},i={id},m={more};");
        } else {
            let _ = write!(out_str(out), "\x1b_Gm={more};");
        }
        out.extend_from_slice(c);
        out.extend_from_slice(b"\x1b\\");
    }
    true
}

fn base64(d: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(d.len().div_ceil(3) * 4);
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}
