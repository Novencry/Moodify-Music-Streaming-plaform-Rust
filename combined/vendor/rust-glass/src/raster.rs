//! Scanline renderer for software adapters. Reuse the same draw list and
//! glyph atlas, then upload one finished frame instead of running DX12 shaders.
use crate::{
    context::Context,
    paint::{Cmd, MaskInst, ShapeInst},
    text::SPRITE_ATLAS_SIZE,
};
use std::collections::HashMap;

#[derive(Default)]
struct Texture {
    w: usize,
    h: usize,
    data: Vec<u8>,
}
#[derive(Default)]
pub(crate) struct Raster {
    glyph: Texture,
    sprite: Texture,
    images: HashMap<u32, Texture>,
    background: Option<(u32, usize, usize, ShapeInst, Vec<u8>)>,
    frame: Vec<u8>,
}
impl Raster {
    pub fn upload(&mut self, ctx: &mut Context) {
        for u in ctx.uploads.drain(..) {
            self.images.insert(
                u.id.0,
                Texture {
                    w: u.w as usize,
                    h: u.h as usize,
                    data: u.rgba,
                },
            );
        }
        for id in ctx.removed_images.drain(..) {
            self.images.remove(&id.0);
            if self.background.as_ref().is_some_and(|c| c.0 == id.0) {
                self.background = None
            }
        }
        let text = &mut ctx.text;
        text.atlas_reset = false;
        for u in text.uploads.drain(..) {
            let (t, n, b) = if u.color {
                (&mut self.sprite, SPRITE_ATLAS_SIZE as usize, 4)
            } else {
                (&mut self.glyph, text.atlas_size as usize, 1)
            };
            if t.w != n {
                let mut data = vec![0; n * n * b];
                for y in 0..t.h.min(n) {
                    let len = t.w.min(n) * b;
                    data[y * n * b..y * n * b + len]
                        .copy_from_slice(&t.data[y * t.w * b..y * t.w * b + len]);
                }
                *t = Texture { w: n, h: n, data };
            }
            for (row, src) in u.data.chunks_exact(u.w as usize * b).enumerate() {
                let at = ((u.y as usize + row) * n + u.x as usize) * b;
                t.data[at..at + src.len()].copy_from_slice(src);
            }
        }
    }
    pub fn draw(&mut self, ctx: &Context, w: usize, h: usize) -> &[u8] {
        let d = &ctx.paint.data;
        self.frame.resize(w * h * 4, 0);
        let mut first = true;
        for cmd in &d.cmds {
            let Cmd::Shapes { start, end, image } = *cmd else {
                continue;
            };
            for s in &d.shapes[start as usize..end as usize] {
                let texture = match s.kind {
                    1 => Some(&self.glyph),
                    2 => Some(&self.sprite),
                    3 => self.images.get(&image.0),
                    _ => None,
                };
                if first {
                    first = false;
                    // The wallpaper is opaque and static between theme changes.
                    if s.kind == 3
                        && s.mask == 0
                        && s.color[3] == 1.
                        && s.radius[0] <= 0.02
                        && s.radius[1] <= 0.02
                        && s.rect[0] <= 0.
                        && s.rect[1] <= 0.
                        && s.rect[2] >= w as f32
                        && s.rect[3] >= h as f32
                        && s.clip[0] <= 0.
                        && s.clip[1] <= 0.
                        && s.clip[2] >= w as f32
                        && s.clip[3] >= h as f32
                    {
                        if let Some((id, cw, ch, prev, px)) = &self.background
                            && (*id, *cw, *ch) == (image.0, w, h)
                            && bytemuck::bytes_of(prev) == bytemuck::bytes_of(s)
                        {
                            self.frame.copy_from_slice(px);
                        } else {
                            paint(&mut self.frame, w, h, s, &d.masks, texture);
                            self.background = Some((image.0, w, h, *s, self.frame.clone()));
                        }
                        continue;
                    }
                    let c = bgra(d.clear);
                    for p in self.frame.chunks_exact_mut(4) {
                        p.copy_from_slice(&c)
                    }
                }
                paint(&mut self.frame, w, h, s, &d.masks, texture);
            }
        }
        &self.frame
    }
}
fn bgra(c: [f32; 4]) -> [u8; 4] {
    [
        (255. * c[2]) as u8,
        (255. * c[1]) as u8,
        (255. * c[0]) as u8,
        255,
    ]
}
fn edge(d: f32) -> f32 {
    (0.5 - d).clamp(0., 1.)
}
fn distance(r: [f32; 4], radius: [f32; 2], x: f32, y: f32) -> f32 {
    let dx = (r[0] - x).max(x - r[2]);
    let dy = (r[1] - y).max(y - r[3]);
    let a = dx + radius[0];
    let b = dy + radius[1];
    if a <= 0. || b <= 0. || radius[0] * radius[1] == 0. {
        return dx.max(dy);
    }
    let rx = a / radius[0];
    let ry = b / radius[1];
    ((rx * rx + ry * ry).sqrt() - 1.) * radius[0].min(radius[1])
}
fn mask_alpha(mut id: u32, masks: &[MaskInst], x: f32, y: f32) -> f32 {
    let mut alpha = 1.;
    while id != 0 && alpha > 0. {
        let m = &masks[id as usize - 1];
        let a = edge(distance(m.rect, m.radius, x, y));
        alpha *= if m.invert > 0.5 { 1. - a } else { a };
        for (f, d) in
            m.feather
                .into_iter()
                .zip([x - m.rect[0], y - m.rect[1], m.rect[2] - x, m.rect[3] - y])
        {
            if f > 0. {
                let t = (d / f).clamp(0., 1.);
                alpha *= t * t * (3. - 2. * t);
            }
        }
        id = m.parent;
    }
    alpha
}
fn paint(
    dst: &mut [u8],
    w: usize,
    h: usize,
    s: &ShapeInst,
    masks: &[MaskInst],
    texture: Option<&Texture>,
) {
    let [l, t, r, b] = s.rect;
    let [cl, ct, cr, cb] = s.clip;
    let pad = 1. + 2.5 * s.soft + if s.kind == 5 { s.stroke } else { 0. };
    let x0 = (l.min(r) - pad).max(cl).floor() as usize;
    let x1 = ((l.max(r) + pad).min(cr).ceil() as usize).min(w);
    let y0 = (t.min(b) - pad).max(ct).floor() as usize;
    let y1 = ((t.max(b) + pad).min(cb).ceil() as usize).min(h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let dx = r - l;
    let dy = b - t;
    let iw = 1. / dx.max(0.001);
    let ih = 1. / dy.max(0.001);
    let base = bgra(s.color);
    for j in y0..y1 {
        let y = j as f32 + 0.5;
        let v = (y - t) * ih;
        // Same smooth vertical front as shape.wgsl, constant across this row.
        let glyph_mix = if s.kind == 1 && s.radius[1] > 0. {
            let f = (0.5 + (s.radius[0] - y) / (2. * s.radius[1])).clamp(0., 1.);
            f * f * (3. - 2. * f)
        } else {
            0.
        };
        let row = &mut dst[(j * w + x0) * 4..(j * w + x1) * 4];
        for (i, p) in row.chunks_exact_mut(4).enumerate() {
            let x = (x0 + i) as f32 + 0.5;
            let u = (x - l) * iw;
            let mut a = 1.0;
            let mut c = base;
            let mut mix = glyph_mix;
            match s.kind {
                1..=3 => {
                    let Some(tex) = texture else { continue };
                    if u < 0. || v < 0. || u >= 1. || v >= 1. || tex.w == 0 || tex.h == 0 {
                        continue;
                    }
                    let tx = ((s.uv[0] + u * (s.uv[2] - s.uv[0])) * tex.w as f32) as usize;
                    let ty = ((s.uv[1] + v * (s.uv[3] - s.uv[1])) * tex.h as f32) as usize;
                    let k = ty.min(tex.h - 1) * tex.w + tx.min(tex.w - 1);
                    if s.kind == 1 {
                        a *= tex.data[k] as f32 / 255.;
                    } else {
                        let src = &tex.data[k * 4..k * 4 + 4];
                        c = [src[2], src[1], src[0], 255];
                        a *= src[3] as f32 / 255.;
                        if s.kind == 3 && s.radius != [0.; 2] {
                            a *= edge(distance(s.rect, s.radius, x, y));
                        }
                    }
                }
                4 => {
                    let q = x - l - dx * 0.5;
                    let z = y - t - dy * 0.5;
                    let rr = dx.min(dy) * 0.5 - s.stroke;
                    let angle = (z.atan2(q) - s.radius[0]).rem_euclid(std::f32::consts::TAU);
                    let end = s.radius[1];
                    let d = if angle <= end {
                        mix = angle / end.max(0.0001);
                        ((q * q + z * z).sqrt() - rr).abs()
                    } else {
                        mix = if angle - end < std::f32::consts::TAU - angle {
                            1.
                        } else {
                            0.
                        };
                        let (sin, cos) = (s.radius[0] + mix * end).sin_cos();
                        ((q - cos * rr).powi(2) + (z - sin * rr).powi(2)).sqrt()
                    };
                    a *= edge(d - s.stroke);
                }
                5 => {
                    let f = (((x - l) * dx + (y - t) * dy) / (dx * dx + dy * dy).max(0.0001))
                        .clamp(0., 1.);
                    a *= edge(
                        ((x - l - dx * f).powi(2) + (y - t - dy * f).powi(2)).sqrt() - s.stroke,
                    );
                }
                _ => {
                    let d = distance(s.rect, s.radius, x, y);
                    a *= if s.stroke > 0. {
                        edge((d + s.stroke * 0.5).abs() - s.stroke * 0.5)
                    } else if s.soft > 0. {
                        1. / (1. + (d / (s.soft * 0.42)).exp())
                    } else {
                        edge(d)
                    };
                    mix = (u * s.uv[0] + v * s.uv[1]).clamp(0., 1.);
                }
            }
            if a <= 0. {
                continue;
            }
            if mix > 0. && s.color != s.color2 {
                let m = std::array::from_fn(|k| s.color[k] + mix * (s.color2[k] - s.color[k]));
                c = bgra(m);
                a *= m[3];
            } else {
                a *= s.color[3];
            }
            if s.mask != 0 {
                a *= mask_alpha(s.mask, masks, x, y);
            }
            if a >= 0.999 {
                p.copy_from_slice(&c)
            } else {
                let alpha = (a * 256.) as u32;
                for k in 0..3 {
                    p[k] = ((p[k] as u32 * (256 - alpha) + c[k] as u32 * alpha + 128) >> 8) as u8;
                }
                p[3] = 255;
            }
        }
    }
}

#[cfg(windows)]
pub(crate) fn present(window: &winit::window::Window, pixels: &[u8], w: u32, h: u32) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDC(hwnd: isize) -> isize;
        fn ReleaseDC(hwnd: isize, dc: isize) -> i32;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn SetDIBitsToDevice(
            dc: isize,
            x: i32,
            y: i32,
            w: u32,
            h: u32,
            sx: i32,
            sy: i32,
            start: u32,
            lines: u32,
            bits: *const u8,
            info: *const u32,
            usage: u32,
        ) -> i32;
    }
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win) = handle.as_raw() else {
        return;
    };
    let hwnd = win.hwnd.get();
    // BITMAPINFOHEADER: top-down BGRA, one plane, 32 bits per pixel, BI_RGB.
    let header = [40u32, w, h.wrapping_neg(), (32 << 16) | 1, 0, 0, 0, 0, 0, 0];
    assert_eq!(pixels.len(), w as usize * h as usize * 4);
    // SAFETY: the live window owns the handle. The 32-bit rows are DWORD-aligned
    // and both buffers remain alive until the synchronous transfer completes.
    unsafe {
        let dc = GetDC(hwnd);
        if dc != 0 {
            SetDIBitsToDevice(
                dc,
                0,
                0,
                w,
                h,
                0,
                0,
                0,
                h,
                pixels.as_ptr(),
                header.as_ptr(),
                0,
            );
            ReleaseDC(hwnd, dc);
        }
    }
}
