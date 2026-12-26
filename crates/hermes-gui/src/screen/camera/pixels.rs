//! The picture formats cameras send, as BGRA (BT.601, limited range, as webcams use).

// Windows converts them itself; tested everywhere.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

fn bgra(y: u8, u: u8, v: u8) -> [u8; 4] {
    let y = (i32::from(y) - 16) * 298;
    let (u, v) = (i32::from(u) - 128, i32::from(v) - 128);
    let to = |n: i32| ((n + 128) >> 8).clamp(0, 255) as u8;
    [
        to(y + 516 * u),
        to(y - 100 * u - 208 * v),
        to(y + 409 * v),
        255,
    ]
}

/// YUY2: two pixels in four bytes. `None` when there are too few bytes.
pub fn yuy2(data: &[u8], stride: usize, width: u32, height: u32) -> Option<Vec<u8>> {
    packed(data, stride, width, height, [0, 1, 3])
}

/// UYVY: the same in another order.
pub fn uyvy(data: &[u8], stride: usize, width: u32, height: u32) -> Option<Vec<u8>> {
    packed(data, stride, width, height, [1, 0, 2])
}

/// `at`: where the first brightness and the two colours are in the four bytes.
fn packed(data: &[u8], stride: usize, width: u32, height: u32, at: [usize; 3]) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = data.get(y * stride..)?.get(..w.div_ceil(2) * 4)?;
        for x in 0..w {
            let p = &row[x / 2 * 4..x / 2 * 4 + 4];
            out.extend_from_slice(&bgra(p[x % 2 * 2 + at[0]], p[at[1]], p[at[2]]));
        }
    }
    Some(out)
}

/// NV12: the brightness, then the colours of 2 x 2 pixels side by side.
pub fn nv12(data: &[u8], stride: usize, width: u32, height: u32) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    let colours = data.get(stride * h..)?;
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = data.get(y * stride..)?.get(..w)?;
        let uv = colours.get(y / 2 * stride..)?.get(..w.div_ceil(2) * 2)?;
        for (x, luma) in row.iter().enumerate() {
            out.extend_from_slice(&bgra(*luma, uv[x / 2 * 2], uv[x / 2 * 2 + 1]));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_colours_come_out_right() {
        assert_eq!(bgra(16, 128, 128), [0, 0, 0, 255]);
        assert_eq!(bgra(235, 128, 128), [255, 255, 255, 255]);
        // Pure red.
        let [b, g, r, _] = bgra(81, 90, 240);
        assert!(b < 4 && g < 4 && r > 250, "{b} {g} {r}");
    }

    #[test]
    fn both_layouts_agree_and_padding_is_skipped() {
        // 2 x 2, all the same colour, with rows padded to 6 and 4 bytes.
        let yuy = [81, 90, 81, 240, 0, 0, 81, 90, 81, 240];
        let nv = [81, 81, 7, 7, 81, 81, 7, 7, 90, 240];
        let a = yuy2(&yuy, 6, 2, 2).unwrap();
        assert_eq!(a, nv12(&nv, 4, 2, 2).unwrap());
        assert_eq!(a.len(), 16);
        let uyvy = [90, 81, 240, 81, 0, 0, 90, 81, 240, 81];
        assert_eq!(a, super::uyvy(&uyvy, 6, 2, 2).unwrap());
    }

    #[test]
    fn a_picture_cut_short_is_refused() {
        assert_eq!(yuy2(&[0; 7], 4, 2, 2), None);
        assert_eq!(nv12(&[0; 5], 2, 2, 2), None);
        assert_eq!(nv12(&[0; 2], 2, 2, 2), None);
    }
}
