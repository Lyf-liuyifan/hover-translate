use std::sync::OnceLock;

use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, SRCCOPY,
};
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;

use crate::capture::{self, WordBounds, WordHit};

const PATCH_W: i32 = 460;
const PATCH_H: i32 = 72;

pub fn word_at(x: i32, y: i32) -> Option<WordHit> {
    let Some(shot) = capture_patch(x, y) else {
        capture::hover_log(format!("屏幕截图失败 ({x},{y})"));
        return None;
    };
    let blank = looks_blank(&shot.pixels);
    // Syntax-colored code (Shiki) makes Windows OCR return an empty line or a
    // word box that does not cover the pointer. The ink under the cursor is
    // the word; OCR only has to read that crop.
    if !blank {
        if let Some(hit) = word_from_ink(&shot, x, y) {
            return Some(hit);
        }
    }
    let Some(result) = recognize(&shot.pixels, shot.width, shot.height) else {
        capture::hover_log(format!("屏幕识别失败 ({x},{y}) blank={blank}"));
        return None;
    };
    let text = result
        .Text()
        .ok()
        .map(|value| value.to_string())
        .unwrap_or_default();
    let preview: String = text.chars().take(80).collect();
    let hit = pick_word(&result, shot.left, shot.top, x, y);
    let picked = hit.as_ref().map(|item| item.word.as_str()).unwrap_or("-");
    capture::hover_log(format!(
        "屏幕识别 ({x},{y}) blank={blank} text={preview:?} -> {picked}"
    ));
    hit
}

#[derive(Clone, Copy)]
struct InkRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl InkRect {
    fn width(self) -> i32 {
        self.right - self.left + 1
    }

    fn height(self) -> i32 {
        self.bottom - self.top + 1
    }
}

fn word_from_ink(shot: &Shot, x: i32, y: i32) -> Option<WordHit> {
    let local_x = x - shot.left;
    let local_y = y - shot.top;
    let bg = background_bgr(&shot.pixels, shot.width, shot.height);
    let rect = word_ink_rect(&shot.pixels, shot.width, shot.height, local_x, local_y, bg)?;
    let (patch, patch_w, patch_h) = render_ink_patch(&shot.pixels, shot.width, rect, bg)?;
    let Some(result) = recognize(&patch, patch_w, patch_h) else {
        capture::hover_log(format!("笔画识别失败 ({x},{y})"));
        return None;
    };
    let text = result
        .Text()
        .ok()
        .map(|value| value.to_string())
        .unwrap_or_default();
    let preview: String = text.chars().take(80).collect();
    let bounds = WordBounds {
        left: shot.left + rect.left,
        top: shot.top + rect.top.min(local_y),
        right: shot.left + rect.right,
        bottom: shot.top + rect.bottom.max(local_y),
    };
    let Some(hit) = word_from_ink_text(&text, bounds, x, y) else {
        capture::hover_log(format!("笔画没认出词 ({x},{y}) text={preview:?}"));
        return None;
    };
    capture::hover_log(format!(
        "笔画取词 ({x},{y}) text={preview:?} -> {}",
        hit.word
    ));
    Some(hit)
}

fn word_from_ink_text(text: &str, bounds: WordBounds, x: i32, y: i32) -> Option<WordHit> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(word) = capture::clean_word(text) {
        return Some(WordHit {
            word,
            bounds: Some(bounds),
        });
    }
    let (word, token_bounds) = capture::token_at_point(text, bounds, x, y)?;
    let bounds = if token_bounds.contains(x, y, 4) {
        token_bounds
    } else {
        bounds
    };
    Some(WordHit {
        word,
        bounds: Some(bounds),
    })
}

fn word_ink_rect(
    pixels: &[u8],
    width: i32,
    height: i32,
    x: i32,
    y: i32,
    bg: [u8; 3],
) -> Option<InkRect> {
    if width < 8 || height < 8 || pixels.len() < (width as usize) * (height as usize) * 4 {
        return None;
    }
    let x = x.clamp(0, width - 1);
    let y = y.clamp(0, height - 1);
    let mut mask = vec![false; (width as usize) * (height as usize)];
    for row in 0..height {
        for col in 0..width {
            let pixel = pixel_at(pixels, width, col, row);
            if color_dist(pixel, bg) >= 96 {
                mask[(row * width + col) as usize] = true;
            }
        }
    }
    let ink = |col: i32, row: i32| -> bool {
        col >= 0 && row >= 0 && col < width && row < height && mask[(row * width + col) as usize]
    };
    let row_score = |row: i32| -> i32 {
        let x0 = (x - 48).max(0);
        let x1 = (x + 48).min(width - 1);
        let mut score = 0;
        for col in x0..=x1 {
            if ink(col, row) {
                score += 1;
            }
        }
        score
    };

    let mut best_row = y;
    let mut best_score = -1;
    for row in (y - 14).max(0)..=(y + 14).min(height - 1) {
        let score = row_score(row);
        if score > best_score {
            best_score = score;
            best_row = row;
        }
    }
    if best_score < 2 || (best_row - y).abs() > 12 {
        return None;
    }

    let mut top = best_row;
    let mut bottom = best_row;
    while top > 0 && top > best_row - 18 && row_score(top - 1) >= 2 {
        top -= 1;
    }
    while bottom + 1 < height && bottom < best_row + 18 && row_score(bottom + 1) >= 2 {
        bottom += 1;
    }

    let mut cols = vec![false; width as usize];
    for col in 0..width {
        for row in top..=bottom {
            if ink(col, row) {
                cols[col as usize] = true;
                break;
            }
        }
    }
    close_holes(&mut cols, 2);
    let mut anchor = x;
    if !cols[x as usize] {
        let left_d = (1..=4).find(|&d| x >= d && cols[(x - d) as usize]);
        let right_d = (1..=4).find(|&d| x + d < width && cols[(x + d) as usize]);
        match (left_d, right_d) {
            (Some(left_d), Some(right_d)) if left_d + right_d <= 4 => {
                for col in (x - left_d)..=(x + right_d) {
                    cols[col as usize] = true;
                }
            }
            (Some(left_d), Some(right_d)) if left_d <= right_d => anchor = x - left_d,
            (Some(_), Some(right_d)) => anchor = x + right_d,
            (Some(left_d), None) => anchor = x - left_d,
            (None, Some(right_d)) => anchor = x + right_d,
            (None, None) => return None,
        }
    }
    let mut left = anchor;
    let mut right = anchor;
    while left > 0 && cols[(left - 1) as usize] {
        left -= 1;
    }
    while right + 1 < width && cols[(right + 1) as usize] {
        right += 1;
    }

    let mut glyph_top = bottom;
    let mut glyph_bottom = top;
    for row in top..=bottom {
        let mut any = false;
        for col in left..=right {
            if ink(col, row) {
                any = true;
                break;
            }
        }
        if any {
            glyph_top = glyph_top.min(row);
            glyph_bottom = glyph_bottom.max(row);
        }
    }
    if glyph_bottom - glyph_top + 1 < 4 || right - left + 1 < 4 {
        return None;
    }
    Some(InkRect {
        left: left.min(x),
        top: glyph_top,
        right: right.max(x),
        bottom: glyph_bottom,
    })
}

fn close_holes(cols: &mut [bool], max_hole: i32) {
    let n = cols.len() as i32;
    let mut index = 0;
    while index < n {
        if cols[index as usize] {
            index += 1;
            continue;
        }
        let start = index;
        while index < n && !cols[index as usize] {
            index += 1;
        }
        if start > 0 && index < n && index - start <= max_hole {
            for hole in start..index {
                cols[hole as usize] = true;
            }
        }
    }
}

fn render_ink_patch(
    pixels: &[u8],
    width: i32,
    rect: InkRect,
    bg: [u8; 3],
) -> Option<(Vec<u8>, i32, i32)> {
    let pad = 10;
    let mut scale = (72 / rect.height().max(1)).clamp(3, 5);
    while (rect.width() + pad * 2) * scale > 1400 && scale > 2 {
        scale -= 1;
    }
    let out_w = (rect.width() + pad * 2) * scale;
    let out_h = (rect.height() + pad * 2) * scale;
    if out_w < 8 || out_h < 8 {
        return None;
    }
    let mut out = vec![255u8; (out_w as usize) * (out_h as usize) * 4];
    for row in rect.top..=rect.bottom {
        for col in rect.left..=rect.right {
            if color_dist(pixel_at(pixels, width, col, row), bg) < 96 {
                continue;
            }
            let origin_x = (col - rect.left + pad) * scale;
            let origin_y = (row - rect.top + pad) * scale;
            for dy in 0..scale {
                for dx in 0..scale {
                    let index = (((origin_y + dy) * out_w + (origin_x + dx)) * 4) as usize;
                    out[index] = 0;
                    out[index + 1] = 0;
                    out[index + 2] = 0;
                    out[index + 3] = 255;
                }
            }
        }
    }
    Some((out, out_w, out_h))
}

fn background_bgr(pixels: &[u8], width: i32, height: i32) -> [u8; 3] {
    let mut samples = Vec::new();
    let step = 4.max(width / 40).max(height / 20);
    let mut push = |col: i32, row: i32| {
        samples.push(pixel_at(pixels, width, col.clamp(0, width - 1), row.clamp(0, height - 1)));
    };
    let mut col = 0;
    while col < width {
        push(col, 0);
        push(col, height - 1);
        col += step;
    }
    let mut row = 0;
    while row < height {
        push(0, row);
        push(width - 1, row);
        row += step;
    }
    if samples.is_empty() {
        return [255, 255, 255];
    }
    let median = |channel: usize| -> u8 {
        let mut values: Vec<u8> = samples.iter().map(|pixel| pixel[channel]).collect();
        values.sort_unstable();
        values[values.len() / 2]
    };
    [median(0), median(1), median(2)]
}

fn pixel_at(pixels: &[u8], width: i32, x: i32, y: i32) -> [u8; 3] {
    let index = ((y * width + x) * 4) as usize;
    [pixels[index], pixels[index + 1], pixels[index + 2]]
}

fn color_dist(pixel: [u8; 3], bg: [u8; 3]) -> u16 {
    (pixel[0] as i16 - bg[0] as i16).unsigned_abs()
        + (pixel[1] as i16 - bg[1] as i16).unsigned_abs()
        + (pixel[2] as i16 - bg[2] as i16).unsigned_abs()
}

fn looks_blank(pixels: &[u8]) -> bool {
    if pixels.len() < 16 {
        return true;
    }
    let mut min = [255u8; 3];
    let mut max = [0u8; 3];
    for pixel in pixels.chunks_exact(4).step_by(48) {
        for channel in 0..3 {
            min[channel] = min[channel].min(pixel[channel]);
            max[channel] = max[channel].max(pixel[channel]);
        }
    }
    max[0] - min[0] < 8 && max[1] - min[1] < 8 && max[2] - min[2] < 8
}

struct Shot {
    pixels: Vec<u8>,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

fn capture_patch(x: i32, y: i32) -> Option<Shot> {
    let left = x - PATCH_W / 2;
    let top = y - PATCH_H / 2;
    let pixels = grab(left, top, PATCH_W, PATCH_H)?;
    Some(Shot {
        pixels,
        left,
        top,
        width: PATCH_W,
        height: PATCH_H,
    })
}

fn grab(left: i32, top: i32, width: i32, height: i32) -> Option<Vec<u8>> {
    unsafe {
        let screen = GetDC(None);
        if screen.0.is_null() {
            return None;
        }
        let pixels = grab_dc(screen, left, top, width, height);
        let _ = ReleaseDC(None, screen);
        pixels
    }
}

unsafe fn grab_dc(screen: HDC, left: i32, top: i32, width: i32, height: i32) -> Option<Vec<u8>> {
    let mem = unsafe { CreateCompatibleDC(Some(screen)) };
    if mem.0.is_null() {
        return None;
    }
    let bitmap = unsafe { CreateCompatibleBitmap(screen, width, height) };
    if bitmap.0.is_null() {
        let _ = unsafe { DeleteDC(mem) };
        return None;
    }
    let previous = unsafe { SelectObject(mem, bitmap.into()) };
    let copied = unsafe { BitBlt(mem, 0, 0, width, height, Some(screen), left, top, SRCCOPY) };
    let pixels = if copied.is_ok() {
        unsafe { dib_pixels(mem, bitmap, width, height) }
    } else {
        None
    };
    if !previous.0.is_null() {
        let _ = unsafe { SelectObject(mem, previous) };
    }
    let _ = unsafe { DeleteObject(bitmap.into()) };
    let _ = unsafe { DeleteDC(mem) };
    pixels
}

unsafe fn dib_pixels(
    dc: HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    width: i32,
    height: i32,
) -> Option<Vec<u8>> {
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
    let lines = unsafe {
        GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return None;
    }
    for pixel in pixels.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    Some(pixels)
}

fn recognize(pixels: &[u8], width: i32, height: i32) -> Option<OcrResult> {
    // Windows OCR is not re-entrant. Overlapping calls fail instead of reading.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let engine = engine()?;
    let writer = DataWriter::new().ok()?;
    writer.WriteBytes(pixels).ok()?;
    let buffer = writer.DetachBuffer().ok()?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width,
        height,
        BitmapAlphaMode::Ignore,
    )
    .ok()?;
    engine.RecognizeAsync(&bitmap).ok()?.get().ok()
}

fn engine() -> Option<&'static OcrEngine> {
    static ENGINE: OnceLock<Option<OcrEngine>> = OnceLock::new();
    ENGINE
        .get_or_init(|| match OcrEngine::TryCreateFromUserProfileLanguages() {
            Ok(engine) => Some(engine),
            Err(err) => {
                eprintln!("屏幕识别不可用: {err}");
                None
            }
        })
        .as_ref()
}

fn pick_word(result: &OcrResult, origin_x: i32, origin_y: i32, x: i32, y: i32) -> Option<WordHit> {
    let lines = result.Lines().ok()?;
    let mut nearest: Option<(i32, WordHit)> = None;
    let count = lines.Size().ok()?;
    for index in 0..count {
        let line = lines.GetAt(index).ok()?;
        let words = line.Words().ok()?;
        let word_count = words.Size().ok()?;
        for word_index in 0..word_count {
            let word = words.GetAt(word_index).ok()?;
            let rect = word.BoundingRect().ok()?;
            let text = word.Text().ok()?.to_string();
            let bounds = WordBounds {
                left: origin_x + rect.X.round() as i32,
                top: origin_y + rect.Y.round() as i32,
                right: origin_x + (rect.X + rect.Width).round() as i32,
                bottom: origin_y + (rect.Y + rect.Height).round() as i32,
            };
            let Some(hit) = word_from_ocr(&text, bounds, x, y) else {
                continue;
            };
            let distance = if bounds.contains(x, y, 6) {
                0
            } else {
                point_distance(bounds, x, y)
            };
            let closer = nearest
                .as_ref()
                .is_none_or(|(previous, _)| distance < *previous);
            if closer {
                nearest = Some((distance, hit));
            }
        }
    }
    let (distance, hit) = nearest?;
    if distance == 0 || distance <= 28 {
        Some(hit)
    } else {
        capture::hover_log(format!(
            "识别到 {:?} 但离光标 {distance} 像素，丢弃",
            hit.word
        ));
        None
    }
}

fn word_from_ocr(text: &str, bounds: WordBounds, x: i32, y: i32) -> Option<WordHit> {
    if let Some(word) = capture::clean_word(text) {
        return Some(WordHit {
            word,
            bounds: bounds.usable().or(Some(bounds)),
        });
    }
    let (word, token_bounds) = capture::token_at_point(text, bounds, x, y)?;
    Some(WordHit {
        word,
        bounds: token_bounds.usable().or(Some(token_bounds)),
    })
}

fn point_distance(bounds: WordBounds, x: i32, y: i32) -> i32 {
    let cx = (bounds.left + bounds.right) / 2;
    let cy = (bounds.top + bounds.bottom) / 2;
    (cx - x).abs() + (cy - y).abs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        CreateFontW, PatBlt, SetBkMode, SetTextColor, TextOutW, CLEARTYPE_QUALITY,
        CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, FW_NORMAL, OUT_DEFAULT_PRECIS, TRANSPARENT,
        WHITENESS,
    };

    #[test]
    fn reads_const_from_a_drawn_code_line() {
        let pixels = draw_line("void f(const T&);").expect("draw");
        let result = recognize(&pixels, 460, 72).expect("ocr");
        let text = result.Text().expect("text").to_string();
        assert!(
            text.to_ascii_lowercase().contains("const"),
            "ocr text was {text}"
        );
        let lines = result.Lines().expect("lines");
        let count = lines.Size().expect("size");
        let mut found = false;
        for index in 0..count {
            let line = lines.GetAt(index).expect("line");
            let words = line.Words().expect("words");
            let word_count = words.Size().expect("word count");
            for word_index in 0..word_count {
                let word = words.GetAt(word_index).expect("word");
                let label = word.Text().expect("label").to_string();
                if !label.to_ascii_lowercase().contains("const") {
                    continue;
                }
                let rect = word.BoundingRect().expect("rect");
                let x = (rect.X + rect.Width / 2.0).round() as i32;
                let y = (rect.Y + rect.Height / 2.0).round() as i32;
                let hit = pick_word(&result, 0, 0, x, y).expect("hit");
                assert!(
                    hit.word.to_ascii_lowercase().contains("const"),
                    "picked {}",
                    hit.word
                );
                found = true;
            }
        }
        assert!(found, "no const word in {text}");
    }

    #[test]
    fn ink_rect_stays_on_the_word_under_the_cursor() {
        let width = 460;
        let height = 72;
        let mut pixels = vec![255u8; (width * height * 4) as usize];
        fill_rect(&mut pixels, width, 30, 70, 28, 46, [0, 0, 0]);
        fill_rect(&mut pixels, width, 100, 170, 28, 46, [20, 80, 180]);
        let bg = background_bgr(&pixels, width, height);
        let gap = word_ink_rect(&pixels, width, height, 84, 36, bg);
        assert!(gap.is_none(), "a gap is not a word");
        let hit = word_ink_rect(&pixels, width, height, 130, 36, bg).expect("word");
        assert!(hit.left >= 96, "left {}", hit.left);
        assert!(hit.right <= 174, "right {}", hit.right);
        assert!(hit.left > 70, "ran into the previous word at {}", hit.left);

        fill_rect(&mut pixels, width, 220, 250, 28, 46, [0, 0, 0]);
        fill_rect(&mut pixels, width, 254, 300, 28, 46, [0, 0, 0]);
        let split = word_ink_rect(&pixels, width, height, 252, 36, bg).expect("letter gap");
        assert!(split.left <= 220 && split.right >= 300, "gap inside a word was treated as two words: {}..{}", split.left, split.right);
        assert!(split.left <= 252 && split.right >= 252);
    }

    #[test]
    fn reads_colored_amount_without_the_word_beside_it() {
        let pixels = draw_colored_words(&[
            ("void", 16, 22, 0x00800080, 22),
            ("amount", 180, 22, 0x000060C0, 22),
        ])
        .expect("draw");
        let bg = background_bgr(&pixels, 460, 72);
        let rect = word_ink_rect(&pixels, 460, 72, 210, 34, bg).expect("ink");
        assert!(rect.left > 100, "ink started at {}", rect.left);
        let shot = Shot {
            pixels,
            left: 0,
            top: 0,
            width: 460,
            height: 72,
        };
        let x = (rect.left + rect.right) / 2;
        let y = (rect.top + rect.bottom) / 2;
        let hit = word_from_ink(&shot, x, y).expect("word");
        assert!(
            hit.word.eq_ignore_ascii_case("amount"),
            "picked {}",
            hit.word
        );
        let bounds = hit.bounds.expect("bounds");
        assert!(bounds.contains(x, y, 4), "bounds {bounds:?} missed {x},{y}");
    }

    fn fill_rect(pixels: &mut [u8], width: i32, left: i32, right: i32, top: i32, bottom: i32, bgr: [u8; 3]) {
        for y in top..=bottom {
            for x in left..=right {
                let index = ((y * width + x) * 4) as usize;
                pixels[index] = bgr[0];
                pixels[index + 1] = bgr[1];
                pixels[index + 2] = bgr[2];
                pixels[index + 3] = 255;
            }
        }
    }

    fn draw_colored_words(words: &[(&str, i32, i32, u32, i32)]) -> Option<Vec<u8>> {
        unsafe {
            let screen = GetDC(None);
            if screen.0.is_null() {
                return None;
            }
            let mem = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 460, 72);
            let previous = SelectObject(mem, bitmap.into());
            let _ = PatBlt(mem, 0, 0, 460, 72, WHITENESS);
            let face: Vec<u16> = "Consolas".encode_utf16().chain(Some(0)).collect();
            for (text, x, y, color, size) in words {
                let font = CreateFontW(
                    *size,
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    windows::core::PCWSTR(face.as_ptr()),
                );
                let old_font = SelectObject(mem, font.into());
                let _ = SetBkMode(mem, TRANSPARENT);
                let _ = SetTextColor(mem, COLORREF(*color));
                let wide: Vec<u16> = text.encode_utf16().collect();
                let _ = TextOutW(mem, *x, *y, &wide);
                if !old_font.0.is_null() {
                    let _ = SelectObject(mem, old_font);
                }
                let _ = DeleteObject(font.into());
            }
            let pixels = dib_pixels(mem, bitmap, 460, 72);
            if !previous.0.is_null() {
                let _ = SelectObject(mem, previous);
            }
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(None, screen);
            pixels
        }
    }

    fn draw_line(text: &str) -> Option<Vec<u8>> {
        unsafe {
            let screen = GetDC(None);
            if screen.0.is_null() {
                return None;
            }
            let mem = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 460, 72);
            let previous = SelectObject(mem, bitmap.into());
            let _ = PatBlt(mem, 0, 0, 460, 72, WHITENESS);
            let face: Vec<u16> = "Consolas".encode_utf16().chain(Some(0)).collect();
            let font = CreateFontW(
                32,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                windows::core::PCWSTR(face.as_ptr()),
            );
            let old_font = SelectObject(mem, font.into());
            let _ = SetBkMode(mem, TRANSPARENT);
            let _ = SetTextColor(mem, COLORREF(0));
            let wide: Vec<u16> = text.encode_utf16().collect();
            let _ = TextOutW(mem, 16, 20, &wide);
            let pixels = dib_pixels(mem, bitmap, 460, 72);
            if !old_font.0.is_null() {
                let _ = SelectObject(mem, old_font);
            }
            let _ = DeleteObject(font.into());
            if !previous.0.is_null() {
                let _ = SelectObject(mem, previous);
            }
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(None, screen);
            pixels
        }
    }
}
