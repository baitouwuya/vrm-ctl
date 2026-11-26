use crate::client::BridgeClient;
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::io::Cursor;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct CaptureRenderOpts {
    pub ortho: bool,
    pub fov: Option<f32>,
    pub zoom: Option<f32>,
    pub y_offset: Option<f32>,
    pub transparent: bool,
}

pub struct ReviewSheet {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub views: Vec<String>,
    pub model_token: Option<String>,
}

pub struct PresetSheet {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub area: String,
    pub total: usize,
    pub offset: usize,
    pub next_offset: Option<usize>,
    pub items: Vec<Value>,
    pub model_token: Option<String>,
}

pub struct ComparisonSheet {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub view: String,
    pub ortho: bool,
    pub ref_size: (u32, u32),
    pub crop: Option<[u32; 4]>,
    pub model_token: Option<String>,
}

pub fn decode_png_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let w = info.width;
    let h = info.height;
    let raw = &buf[..info.buffer_size()];

    let mut rgba = vec![255u8; (w * h * 4) as usize];
    match info.color_type {
        png::ColorType::Rgba => {
            rgba.copy_from_slice(raw);
        }
        png::ColorType::Rgb => {
            for (i, px) in raw.chunks_exact(3).enumerate() {
                rgba[i * 4] = px[0];
                rgba[i * 4 + 1] = px[1];
                rgba[i * 4 + 2] = px[2];
                rgba[i * 4 + 3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (i, px) in raw.chunks_exact(2).enumerate() {
                rgba[i * 4] = px[0];
                rgba[i * 4 + 1] = px[0];
                rgba[i * 4 + 2] = px[0];
                rgba[i * 4 + 3] = px[1];
            }
        }
        png::ColorType::Grayscale => {
            for (i, &g) in raw.iter().enumerate() {
                rgba[i * 4] = g;
                rgba[i * 4 + 1] = g;
                rgba[i * 4 + 2] = g;
                rgba[i * 4 + 3] = 255;
            }
        }
        other => bail!("Unsupported PNG color type {other:?}"),
    }
    Ok((w, h, rgba))
}

fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let mut png_out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
    }
    Ok(png_out)
}

fn save_if_requested(out_path: Option<&Path>, bytes: &[u8]) -> Result<()> {
    if let Some(p) = out_path {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(p, bytes)?;
    }
    Ok(())
}

fn resize_bilinear_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return vec![0u8; (dw * dh * 4) as usize];
    }
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let mut dst = vec![0u8; (dw * dh * 4) as usize];
    for y in 0..dh {
        let fy = ((y as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f32;
        for x in 0..dw {
            let fx = ((x as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - x0 as f32;

            let idx00 = ((y0 * sw + x0) * 4) as usize;
            let idx10 = ((y0 * sw + x1) * 4) as usize;
            let idx01 = ((y1 * sw + x0) * 4) as usize;
            let idx11 = ((y1 * sw + x1) * 4) as usize;
            let out_i = ((y * dw + x) * 4) as usize;

            for c in 0..4 {
                let v00 = src[idx00 + c] as f32;
                let v10 = src[idx10 + c] as f32;
                let v01 = src[idx01 + c] as f32;
                let v11 = src[idx11 + c] as f32;
                let top = v00 * (1.0 - wx) + v10 * wx;
                let bot = v01 * (1.0 - wx) + v11 * wx;
                dst[out_i + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

fn crop_rgba(src: &[u8], sw: u32, sh: u32, x: u32, y: u32, cw: u32, ch: u32) -> Result<(u32, u32, Vec<u8>)> {
    if x >= sw || y >= sh {
        bail!("Crop origin ({x}, {y}) outside image dimensions {sw}x{sh}");
    }
    let w = cw.min(sw - x).max(1);
    let h = ch.min(sh - y).max(1);
    let mut out = vec![0u8; (w * h * 4) as usize];
    for row in 0..h {
        let s_off = (((y + row) * sw + x) * 4) as usize;
        let d_off = ((row * w) * 4) as usize;
        let len = (w * 4) as usize;
        out[d_off..d_off + len].copy_from_slice(&src[s_off..s_off + len]);
    }
    Ok((w, h, out))
}

fn fit_into_square_rgba(src: &[u8], sw: u32, sh: u32, tile_sz: u32, bg: [u8; 4]) -> Vec<u8> {
    let mut canvas = vec![0u8; (tile_sz * tile_sz * 4) as usize];
    for px in canvas.chunks_exact_mut(4) {
        px.copy_from_slice(&bg);
    }
    if sw == 0 || sh == 0 {
        return canvas;
    }
    let scale = (tile_sz as f32 / sw as f32).min(tile_sz as f32 / sh as f32);
    let dw = ((sw as f32 * scale).round() as u32).clamp(1, tile_sz);
    let dh = ((sh as f32 * scale).round() as u32).clamp(1, tile_sz);
    let scaled = resize_bilinear_rgba(src, sw, sh, dw, dh);
    let ox = (tile_sz - dw) / 2;
    let oy = (tile_sz - dh) / 2;
    for y in 0..dh {
        for x in 0..dw {
            let si = ((y * dw + x) * 4) as usize;
            let di = (((oy + y) * tile_sz + (ox + x)) * 4) as usize;
            let a = scaled[si + 3] as f32 / 255.0;
            for c in 0..3 {
                canvas[di + c] = (scaled[si + c] as f32 * a + canvas[di + c] as f32 * (1.0 - a))
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            canvas[di + 3] = 255;
        }
    }
    canvas
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '%' => [0x19, 0x19, 0x02, 0x04, 0x08, 0x13, 0x13],
        '(' | '[' => [0x06, 0x08, 0x08, 0x08, 0x08, 0x08, 0x06],
        ')' | ']' => [0x0C, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0C],
        '_' | '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        _ => [0x00; 7],
    }
}

fn draw_badge_scaled(
    canvas: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    x0: u32,
    y0: u32,
    text: &str,
    scale: u32,
) {
    let scale = scale.max(1);
    let char_adv = 6 * scale;
    let pad_x = 4 * scale;
    let pad_y = 2 * scale;
    let box_w = pad_x * 2 + (text.chars().count() as u32) * char_adv;
    let box_h = pad_y * 2 + 7 * scale;

    for dy in 0..box_h {
        let py = y0 + dy;
        if py >= canvas_h {
            break;
        }
        for dx in 0..box_w {
            let px = x0 + dx;
            if px >= canvas_w {
                break;
            }
            let idx = ((py * canvas_w + px) * 4) as usize;
            canvas[idx] = (canvas[idx] as u16 / 4) as u8;
            canvas[idx + 1] = (canvas[idx + 1] as u16 / 4) as u8;
            canvas[idx + 2] = (canvas[idx + 2] as u16 / 4) as u8;
            canvas[idx + 3] = 255;
        }
    }

    for (ci, ch) in text.chars().enumerate() {
        let rows = glyph_5x7(ch);
        let cx = x0 + pad_x + (ci as u32) * char_adv;
        let cy = y0 + pad_y;
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits & (1 << (4 - rx))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cx + rx * scale + sx;
                            let py = cy + (ry as u32) * scale + sy;
                            if px < canvas_w && py < canvas_h {
                                let idx = ((py * canvas_w + px) * 4) as usize;
                                canvas[idx] = 255;
                                canvas[idx + 1] = 255;
                                canvas[idx + 2] = 255;
                                canvas[idx + 3] = 255;
                            }
                        }
                    }
                }
            }
        }
    }
}

pub fn build_review_sheet(
    client: &mut BridgeClient,
    views: &[String],
    tile_size: u32,
    opts: &CaptureRenderOpts,
    out_path: Option<&Path>,
) -> Result<ReviewSheet> {
    let default_views = vec![
        "front".to_string(),
        "three_quarter".to_string(),
        "side".to_string(),
        "full_front".to_string(),
    ];
    let use_views = if views.is_empty() {
        default_views.as_slice()
    } else {
        views
    };
    if use_views.len() > 6 {
        bail!("review sheet supports at most 6 views per sheet");
    }

    let tile_sz = tile_size.clamp(256, 1024);
    let mut tiles: Vec<(String, u32, u32, Vec<u8>)> = Vec::with_capacity(use_views.len());
    let mut model_token = None;

    for v in use_views {
        let mut req = json!({
            "view": v,
            "size": tile_sz,
            "ortho": opts.ortho,
            "transparent": opts.transparent,
            "return_base64": true,
        });
        if let Some(fov) = opts.fov {
            req["fov"] = json!(fov);
        }
        if let Some(zoom) = opts.zoom {
            req["zoom"] = json!(zoom);
        }
        if let Some(yo) = opts.y_offset {
            req["y_offset"] = json!(yo);
        }
        let res = client.call("screenshot", req)?;
        if model_token.is_none() {
            model_token = res
                .get("model_token")
                .and_then(|t| t.as_str())
                .map(|s| s.to_string());
        }
        let b64 = res
            .get("base64")
            .and_then(|b| b.as_str())
            .ok_or_else(|| anyhow!("Missing base64 PNG for view '{v}'"))?;
        let raw_png = base64::engine::general_purpose::STANDARD.decode(b64)?;
        let (w, h, rgba) = decode_png_rgba(&raw_png)?;
        tiles.push((v.clone(), w, h, rgba));
    }

    let n = tiles.len();
    let (cols, rows) = match n {
        1 => (1u32, 1u32),
        2 => (2, 1),
        3 | 4 => (2, 2),
        _ => (3, 2),
    };
    let gap = 2u32;
    let sheet_w = cols * tile_sz + (cols - 1) * gap;
    let sheet_h = rows * tile_sz + (rows - 1) * gap;
    let mut canvas = vec![28u8; (sheet_w * sheet_h * 4) as usize];
    for px in canvas.chunks_exact_mut(4) {
        px[3] = 255;
    }

    for (idx, (vname, tw, th, trgba)) in tiles.iter().enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let ox = col * (tile_sz + gap);
        let oy = row * (tile_sz + gap);

        let copy_w = (*tw).min(tile_sz);
        let copy_h = (*th).min(tile_sz);
        for y in 0..copy_h {
            let src_off = (y * (*tw) * 4) as usize;
            let dst_off = (((oy + y) * sheet_w + ox) * 4) as usize;
            let row_bytes = (copy_w * 4) as usize;
            canvas[dst_off..dst_off + row_bytes]
                .copy_from_slice(&trgba[src_off..src_off + row_bytes]);
        }

        let badge = format!("#{} {}", idx + 1, vname);
        draw_badge_scaled(&mut canvas, sheet_w, sheet_h, ox + 6, oy + 6, &badge, 2);
    }

    let png_out = encode_png_rgba(sheet_w, sheet_h, &canvas)?;
    save_if_requested(out_path, &png_out)?;

    Ok(ReviewSheet {
        png_bytes: png_out,
        width: sheet_w,
        height: sheet_h,
        views: use_views.to_vec(),
        model_token,
    })
}

pub fn review_to_json(sheet: &ReviewSheet, saved_path: Option<&Path>, include_b64: bool) -> Value {
    let mut out = json!({
        "ok": true,
        "views": sheet.views,
        "width": sheet.width,
        "height": sheet.height,
        "bytes": sheet.png_bytes.len(),
        "mime_type": "image/png",
        "model_token": sheet.model_token,
    });
    if let Some(p) = saved_path {
        out["path"] = json!(p.to_string_lossy());
    }
    if include_b64 {
        out["base64"] = json!(base64::engine::general_purpose::STANDARD.encode(&sheet.png_bytes));
    }
    out
}

pub fn build_preset_sheet(
    client: &mut BridgeClient,
    req_params: Value,
    tile_size: u32,
    out_path: Option<&Path>,
) -> Result<PresetSheet> {
    let requested_cat = req_params
        .get("category")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let tile_sz = tile_size.clamp(128, 384);
    let res = client.call("preset_thumbnails", req_params)?;
    let area = res
        .get("area")
        .and_then(|v| v.as_str())
        .unwrap_or("face")
        .to_string();
    let total = res.get("total").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let offset = res.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let next_offset = res
        .get("next_offset")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    let model_token = res
        .get("model_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let raw_items = res
        .get("presets")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if raw_items.is_empty() {
        let avail: Vec<&str> = res
            .get("categories")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| c.get("category").and_then(|s| s.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let tip = if area.eq_ignore_ascii_case("face")
            && requested_cat
                .as_deref()
                .map(|c| c.eq_ignore_ascii_case("eyeiris") || c.eq_ignore_ascii_case("iris"))
                .unwrap_or(false)
        {
            " Tip: for iris presets in area 'face', use category 'Eye'."
        } else {
            ""
        };
        if avail.is_empty() {
            bail!("No matching presets found for preview sheet (area='{area}').{tip}");
        } else {
            bail!(
                "No matching presets found for preview sheet (area='{area}', category={:?}). Available categories: [{}].{tip}",
                requested_cat,
                avail.join(", ")
            );
        }
    }

    let n = raw_items.len();
    let cols = match n {
        1 => 1u32,
        2 => 2,
        3 | 4 => 2,
        5..=9 => 3,
        10..=16 => 4,
        17..=25 => 5,
        _ => 6,
    };
    let rows = (n as u32).div_ceil(cols);
    let gap = 3u32;
    let sheet_w = cols * tile_sz + (cols - 1) * gap;
    let sheet_h = rows * tile_sz + (rows - 1) * gap;
    let mut canvas = vec![24u8; (sheet_w * sheet_h * 4) as usize];
    for px in canvas.chunks_exact_mut(4) {
        px[3] = 255;
    }

    let mut clean_items = Vec::with_capacity(n);
    for (slot_i, mut item) in raw_items.into_iter().enumerate() {
        let col = (slot_i as u32) % cols;
        let row = (slot_i as u32) / cols;
        let ox = col * (tile_sz + gap);
        let oy = row * (tile_sz + gap);

        let idx_in_cat = item.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
        let selected = item
            .get("selected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let cat = item
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let b64_opt = item
            .get("png_base64")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(obj) = item.as_object_mut() {
            obj.remove("png_base64");
        }

        let tile_rgba = if let Some(b64) = b64_opt {
            if let Ok(png_bytes) = base64::engine::general_purpose::STANDARD.decode(&b64) {
                if let Ok((tw, th, trgba)) = decode_png_rgba(&png_bytes) {
                    fit_into_square_rgba(&trgba, tw, th, tile_sz, [238, 238, 242, 255])
                } else {
                    vec![70u8; (tile_sz * tile_sz * 4) as usize]
                }
            } else {
                vec![70u8; (tile_sz * tile_sz * 4) as usize]
            }
        } else {
            vec![70u8; (tile_sz * tile_sz * 4) as usize]
        };

        for y in 0..tile_sz {
            let src_off = (y * tile_sz * 4) as usize;
            let dst_off = (((oy + y) * sheet_w + ox) * 4) as usize;
            let row_bytes = (tile_sz * 4) as usize;
            canvas[dst_off..dst_off + row_bytes]
                .copy_from_slice(&tile_rgba[src_off..src_off + row_bytes]);
        }

        if selected {
            // Draw 3px green highlight border for the currently active preset
            for t in 0..3u32 {
                for x in 0..tile_sz {
                    for &yy in &[oy + t, oy + tile_sz - 1 - t] {
                        let di = ((yy * sheet_w + (ox + x)) * 4) as usize;
                        canvas[di] = 46;
                        canvas[di + 1] = 213;
                        canvas[di + 2] = 115;
                        canvas[di + 3] = 255;
                    }
                }
                for y in 0..tile_sz {
                    for &xx in &[ox + t, ox + tile_sz - 1 - t] {
                        let di = (((oy + y) * sheet_w + xx) * 4) as usize;
                        canvas[di] = 46;
                        canvas[di + 1] = 213;
                        canvas[di + 2] = 115;
                        canvas[di + 3] = 255;
                    }
                }
            }
        }

        let short_cat: String = cat.chars().take(10).collect();
        let badge = if selected {
            format!("#{idx_in_cat} {short_cat} [ON]")
        } else {
            format!("#{idx_in_cat} {short_cat}")
        };
        let font_scale = if tile_sz >= 220 { 2 } else { 1 };
        draw_badge_scaled(
            &mut canvas,
            sheet_w,
            sheet_h,
            ox + 4,
            oy + 4,
            &badge,
            font_scale,
        );
        clean_items.push(item);
    }

    let png_out = encode_png_rgba(sheet_w, sheet_h, &canvas)?;
    save_if_requested(out_path, &png_out)?;

    Ok(PresetSheet {
        png_bytes: png_out,
        width: sheet_w,
        height: sheet_h,
        area,
        total,
        offset,
        next_offset,
        items: clean_items,
        model_token,
    })
}

pub fn preset_sheet_to_json(sheet: &PresetSheet, saved_path: Option<&Path>) -> Value {
    let mut out = json!({
        "ok": true,
        "area": sheet.area,
        "total": sheet.total,
        "offset": sheet.offset,
        "next_offset": sheet.next_offset,
        "count": sheet.items.len(),
        "width": sheet.width,
        "height": sheet.height,
        "bytes": sheet.png_bytes.len(),
        "mime_type": "image/png",
        "model_token": sheet.model_token,
        "presets": sheet.items,
    });
    if let Some(p) = saved_path {
        out["path"] = json!(p.to_string_lossy());
    }
    out
}

fn draw_proportion_rulers(canvas: &mut [u8], sheet_w: u32, sheet_h: u32, ox: u32, oy: u32, tw: u32, th: u32) {
    for &pct in &[10u32, 25, 50, 75, 90] {
        let py = oy + (th * pct) / 100;
        if py >= sheet_h {
            continue;
        }
        for x in 0..tw {
            // Dashed guide every 6 pixels
            if (x / 6) % 2 == 0 {
                let idx = ((py * sheet_w + ox + x) * 4) as usize;
                canvas[idx] = ((canvas[idx] as u16 + 90) / 2).min(255) as u8;
                canvas[idx + 1] = ((canvas[idx + 1] as u16 + 190) / 2).min(255) as u8;
                canvas[idx + 2] = ((canvas[idx + 2] as u16 + 255) / 2).min(255) as u8;
                canvas[idx + 3] = 255;
            }
        }
    }
}

pub fn build_comparison_sheet(
    client: &mut BridgeClient,
    ref_path: &Path,
    crop: Option<[u32; 4]>,
    view: &str,
    tile_size: u32,
    opts: &CaptureRenderOpts,
    out_path: Option<&Path>,
) -> Result<ComparisonSheet> {
    if !ref_path.is_file() {
        bail!("Reference image not found: '{}'", ref_path.display());
    }
    let tile_sz = tile_size.clamp(256, 1024);

    // Load reference PNG directly in Rust, or decode JPEG/other via Unity ImageConversion on bridge
    let ext = ref_path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let (mut rw, mut rh, mut ref_rgba) = if ext == "png" {
        let bytes = std::fs::read(ref_path)?;
        decode_png_rgba(&bytes)?
    } else {
        let abs = std::fs::canonicalize(ref_path)
            .unwrap_or_else(|_| ref_path.to_path_buf())
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string();
        let dec = client.call("decode_image", json!({ "path": abs }))?;
        let b64 = dec
            .get("base64")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Bridge decode_image returned no base64"))?;
        let png_bytes = base64::engine::general_purpose::STANDARD.decode(b64)?;
        decode_png_rgba(&png_bytes)?
    };
    let orig_ref_size = (rw, rh);

    if let Some([cx, cy, cw, ch]) = crop {
        let (nw, nh, cropped) = crop_rgba(&ref_rgba, rw, rh, cx, cy, cw, ch)?;
        rw = nw;
        rh = nh;
        ref_rgba = cropped;
    }

    let ref_panel = fit_into_square_rgba(&ref_rgba, rw, rh, tile_sz, [245, 245, 248, 255]);

    // Capture VRoid render with transparent alpha for silhouette overlay!
    let mut cap_req = json!({
        "view": view,
        "size": tile_sz,
        "ortho": opts.ortho,
        "transparent": true,
        "return_base64": true,
    });
    if let Some(fov) = opts.fov {
        cap_req["fov"] = json!(fov);
    }
    if let Some(zoom) = opts.zoom {
        cap_req["zoom"] = json!(zoom);
    }
    if let Some(yo) = opts.y_offset {
        cap_req["y_offset"] = json!(yo);
    }
    let vres = client.call("screenshot", cap_req)?;
    let model_token = vres
        .get("model_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let vb64 = vres
        .get("base64")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing base64 PNG from screenshot"))?;
    let vpng = base64::engine::general_purpose::STANDARD.decode(vb64)?;
    let (vw, vh, vroid_raw) = decode_png_rgba(&vpng)?;
    let vroid_rgba = resize_bilinear_rgba(&vroid_raw, vw, vh, tile_sz, tile_sz);

    // Panel 2: VRoid over clean light studio gray [242, 242, 246]
    let mut vroid_panel = vec![0u8; (tile_sz * tile_sz * 4) as usize];
    // Panel 3: 50% Reference + 50% VRoid + bright cyan contour outline on VRoid silhouette!
    let mut overlay_panel = vec![0u8; (tile_sz * tile_sz * 4) as usize];

    for y in 0..tile_sz {
        for x in 0..tile_sz {
            let i = ((y * tile_sz + x) * 4) as usize;
            let va = vroid_rgba[i + 3] as f32 / 255.0;

            for c in 0..3 {
                vroid_panel[i + c] = (vroid_rgba[i + c] as f32 * va + 242.0 * (1.0 - va))
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            vroid_panel[i + 3] = 255;

            // Detect 1px silhouette contour on VRoid alpha
            let inside = vroid_rgba[i + 3] > 96;
            let mut is_edge = false;
            if inside {
                for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx >= 0 && nx < tile_sz as i32 && ny >= 0 && ny < tile_sz as i32 {
                        let ni = (((ny as u32) * tile_sz + (nx as u32)) * 4) as usize;
                        if vroid_rgba[ni + 3] <= 96 {
                            is_edge = true;
                            break;
                        }
                    }
                }
            }

            if is_edge {
                overlay_panel[i] = 0;
                overlay_panel[i + 1] = 230;
                overlay_panel[i + 2] = 255;
                overlay_panel[i + 3] = 255;
            } else {
                let blend = va * 0.55;
                for c in 0..3 {
                    overlay_panel[i + c] =
                        (vroid_rgba[i + c] as f32 * blend + ref_panel[i + c] as f32 * (1.0 - blend))
                            .round()
                            .clamp(0.0, 255.0) as u8;
                }
                overlay_panel[i + 3] = 255;
            }
        }
    }

    let gap = 3u32;
    let sheet_w = 3 * tile_sz + 2 * gap;
    let sheet_h = tile_sz;
    let mut canvas = vec![24u8; (sheet_w * sheet_h * 4) as usize];
    for px in canvas.chunks_exact_mut(4) {
        px[3] = 255;
    }

    for (p_idx, (panel, title)) in [
        (&ref_panel, "#1 REF"),
        (&vroid_panel, if opts.ortho { "#2 VROID (ORTHO)" } else { "#2 VROID" }),
        (&overlay_panel, "#3 OVERLAY"),
    ]
    .into_iter()
    .enumerate()
    {
        let ox = (p_idx as u32) * (tile_sz + gap);
        for y in 0..tile_sz {
            let s_off = (y * tile_sz * 4) as usize;
            let d_off = ((y * sheet_w + ox) * 4) as usize;
            let len = (tile_sz * 4) as usize;
            canvas[d_off..d_off + len].copy_from_slice(&panel[s_off..s_off + len]);
        }
        draw_proportion_rulers(&mut canvas, sheet_w, sheet_h, ox, 0, tile_sz, tile_sz);
        draw_badge_scaled(&mut canvas, sheet_w, sheet_h, ox + 6, 6, title, 2);
    }

    let png_out = encode_png_rgba(sheet_w, sheet_h, &canvas)?;
    save_if_requested(out_path, &png_out)?;

    Ok(ComparisonSheet {
        png_bytes: png_out,
        width: sheet_w,
        height: sheet_h,
        view: view.to_string(),
        ortho: opts.ortho,
        ref_size: orig_ref_size,
        crop,
        model_token,
    })
}

pub fn comparison_to_json(sheet: &ComparisonSheet, saved_path: Option<&Path>) -> Value {
    let mut out = json!({
        "ok": true,
        "view": sheet.view,
        "ortho": sheet.ortho,
        "reference_dimensions": [sheet.ref_size.0, sheet.ref_size.1],
        "crop": sheet.crop,
        "width": sheet.width,
        "height": sheet.height,
        "bytes": sheet.png_bytes.len(),
        "mime_type": "image/png",
        "model_token": sheet.model_token,
    });
    if let Some(p) = saved_path {
        out["path"] = json!(p.to_string_lossy());
    }
    out
}
