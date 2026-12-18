use cosmic_text::{Attrs, Buffer, FontSystem, Metrics, Shaping, Wrap};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn shape(fonts: &mut FontSystem, text: &str, size: f32, width: Option<f32>) -> Buffer {
    let mut buffer = Buffer::new(fonts, Metrics::new(size, size * 1.3));
    buffer.set_wrap(if width.is_some() {
        Wrap::WordOrGlyph
    } else {
        Wrap::None
    });
    buffer.set_size(width, None);
    buffer.set_text(text, &Attrs::new(), Shaping::Advanced, None);
    buffer.shape_until_scroll(fonts, false);
    buffer
}

pub fn measure_width(fonts: &mut FontSystem, text: &str, font_size: f32) -> f32 {
    if text.is_empty() || font_size <= 0.0 {
        return 0.0;
    }
    // Advanced shaping requires at least one face, even for missing glyphs.
    if fonts.db().is_empty() {
        return text.lines().map(UnicodeWidthStr::width).max().unwrap_or(0) as f32
            * font_size
            * 0.5;
    }
    shape(fonts, text, font_size, None)
        .layout_runs()
        .map(|run| run.line_w)
        .fold(0., f32::max)
}

pub fn measure_button_size(
    fonts: &mut FontSystem,
    text: &str,
    font_size: f32,
    pad_x: f32,
    min_w: f32,
    height: f32,
) -> (f32, f32) {
    (
        (measure_width(fonts, text, font_size) + 2. * pad_x).max(min_w),
        height,
    )
}

pub fn wrap_text(
    fonts: &mut FontSystem,
    text: &str,
    font_size: f32,
    max_width: f32,
) -> (Vec<String>, f32) {
    if text.is_empty() || font_size <= 0.0 {
        return (Vec::new(), 0.);
    }
    let mut lines = Vec::new();
    if fonts.db().is_empty() {
        for paragraph in text.split('\n') {
            let mut line = String::new();
            let mut width = 0.;
            for cluster in paragraph.trim_end_matches('\r').graphemes(true) {
                let advance = cluster.width() as f32 * font_size * 0.5;
                if !line.is_empty() && width + advance > max_width {
                    lines.push(std::mem::take(&mut line));
                    width = 0.;
                }
                line.push_str(cluster);
                width += advance;
            }
            lines.push(line);
        }
        let height = lines.len() as f32 * font_size * 1.3;
        return (lines, height);
    }
    let buffer = shape(fonts, text, font_size, Some(max_width.max(1.)));
    let mut height = 0.;
    let mut runs = buffer.layout_runs().peekable();
    let mut start = 0;
    while let Some(run) = runs.next() {
        // Break at the next cluster to retain spaces omitted by the line breaker.
        let next = runs
            .peek()
            .filter(|next| next.line_i == run.line_i)
            .and_then(|next| next.glyphs.iter().map(|g| g.start).min());
        let end = next.unwrap_or(run.text.len()).max(start);
        lines.push(run.text[start..end].to_owned());
        start = if next.is_some() { end } else { 0 };
        height += run.line_height;
    }
    (lines, height)
}
