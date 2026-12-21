//! Self-developed screenshot annotation engine.
//!
//! Shapes are rasterized directly into packed RGB8 pixels with clipping and
//! anti-aliased strokes. No external font or graphics library is used: text is
//! drawn with a small built-in vector stroke font (printable ASCII).

use crate::error::{ErrorCode, ErrorKind, Result, RsreError};
use crate::image::RgbImage;
use crate::unicode_font::FontRenderer;

/// 8-bit sRGB color used by annotation primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parse `#RRGGBB`, `RRGGBB` or one of a few common color names.
    pub fn parse(input: &str) -> Result<Self> {
        let text = input.trim();
        let named = match text.to_ascii_lowercase().as_str() {
            "red" => Some(Self::rgb(255, 59, 48)),
            "orange" => Some(Self::rgb(255, 149, 0)),
            "yellow" => Some(Self::rgb(255, 204, 0)),
            "green" => Some(Self::rgb(52, 199, 89)),
            "blue" => Some(Self::rgb(0, 122, 255)),
            "white" => Some(Self::rgb(255, 255, 255)),
            "black" => Some(Self::rgb(0, 0, 0)),
            _ => None,
        };
        if let Some(color) = named {
            return Ok(color);
        }
        let hex = text.strip_prefix('#').unwrap_or(text);
        if hex.len() != 6 || !hex.is_ascii() {
            return Err(invalid_color(input));
        }
        let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| invalid_color(input))?;
        let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| invalid_color(input))?;
        let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| invalid_color(input))?;
        Ok(Self { r, g, b })
    }

    const fn luminance(self) -> u32 {
        2126 * self.r as u32 + 7152 * self.g as u32 + 722 * self.b as u32
    }
}

fn invalid_color(input: &str) -> RsreError {
    RsreError::config(format!(
        "invalid color '{input}' (expected #RRGGBB, RRGGBB or a color name)"
    ))
}

/// One annotation primitive in image pixel coordinates (top-left origin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Annotation {
    Rect {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: Color,
        thickness: u32,
        filled: bool,
    },
    Ellipse {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: Color,
        thickness: u32,
        filled: bool,
    },
    Line {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: Color,
        thickness: u32,
    },
    Arrow {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: Color,
        thickness: u32,
    },
    Text {
        x: i32,
        y: i32,
        text: String,
        color: Color,
        scale: u32,
    },
    /// Filled numbered circle centered at `(x, y)` with the contrasting label inside.
    Number {
        x: i32,
        y: i32,
        radius: u32,
        color: Color,
        label: String,
    },
    Mosaic {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        block: u32,
    },
    Highlight {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: Color,
        alpha: u8,
    },
    Redact {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: Color,
    },
}

impl Annotation {
    /// Parse one command-line annotation specification.
    ///
    /// Supported forms:
    /// `rect:x,y,w,h[,color[,thickness[,filled]]]`,
    /// `ellipse:` same fields as rect,
    /// `line:x1,y1,x2,y2[,color[,thickness]]`, `arrow:` same as line,
    /// `text:x,y,scale,color,text...`, `number:x,y,radius,color,label`,
    /// `mosaic:x,y,w,h,block`, `highlight:x,y,w,h,color,alpha`,
    /// `redact:x,y,w,h,color`.
    pub fn parse(spec: &str) -> Result<Self> {
        let (kind, rest) = spec
            .split_once(':')
            .ok_or_else(|| invalid_spec(spec, "expected <kind>:<args>"))?;
        let kind = kind.trim().to_ascii_lowercase();
        let annotation = match kind.as_str() {
            "rect" | "ellipse" => {
                let fields: Vec<&str> = rest.split(',').map(str::trim).collect();
                if !(4..=7).contains(&fields.len()) {
                    return Err(invalid_spec(
                        spec,
                        "expected x,y,w,h[,color[,thickness[,filled]]]",
                    ));
                }
                let x = parse_i32(fields[0], spec, "x")?;
                let y = parse_i32(fields[1], spec, "y")?;
                let width = parse_u32(fields[2], spec, "width")?;
                let height = parse_u32(fields[3], spec, "height")?;
                let color = match fields.get(4) {
                    Some(v) => Color::parse(v)?,
                    None => Color::rgb(255, 59, 48),
                };
                let thickness = match fields.get(5) {
                    Some(v) => parse_u32(v, spec, "thickness")?,
                    None => 4,
                };
                let filled = match fields.get(6) {
                    Some(v) => parse_bool(v, spec)?,
                    None => false,
                };
                if kind == "rect" {
                    Self::Rect {
                        x,
                        y,
                        width,
                        height,
                        color,
                        thickness,
                        filled,
                    }
                } else {
                    Self::Ellipse {
                        x,
                        y,
                        width,
                        height,
                        color,
                        thickness,
                        filled,
                    }
                }
            }
            "line" | "arrow" => {
                let fields: Vec<&str> = rest.split(',').map(str::trim).collect();
                if !(4..=6).contains(&fields.len()) {
                    return Err(invalid_spec(
                        spec,
                        "expected x1,y1,x2,y2[,color[,thickness]]",
                    ));
                }
                let x1 = parse_i32(fields[0], spec, "x1")?;
                let y1 = parse_i32(fields[1], spec, "y1")?;
                let x2 = parse_i32(fields[2], spec, "x2")?;
                let y2 = parse_i32(fields[3], spec, "y2")?;
                let color = match fields.get(4) {
                    Some(v) => Color::parse(v)?,
                    None => Color::rgb(255, 59, 48),
                };
                let thickness = match fields.get(5) {
                    Some(v) => parse_u32(v, spec, "thickness")?,
                    None => 4,
                };
                if kind == "line" {
                    Self::Line {
                        x1,
                        y1,
                        x2,
                        y2,
                        color,
                        thickness,
                    }
                } else {
                    Self::Arrow {
                        x1,
                        y1,
                        x2,
                        y2,
                        color,
                        thickness,
                    }
                }
            }
            "text" => {
                let fields: Vec<&str> = rest.splitn(5, ',').collect();
                if fields.len() != 5 {
                    return Err(invalid_spec(spec, "expected x,y,scale,color,text"));
                }
                Self::Text {
                    x: parse_i32(fields[0], spec, "x")?,
                    y: parse_i32(fields[1], spec, "y")?,
                    scale: parse_u32(fields[2], spec, "scale")?,
                    color: Color::parse(fields[3])?,
                    text: fields[4].to_owned(),
                }
            }
            "number" => {
                let fields: Vec<&str> = rest.splitn(5, ',').collect();
                if fields.len() != 5 {
                    return Err(invalid_spec(spec, "expected x,y,radius,color,label"));
                }
                Self::Number {
                    x: parse_i32(fields[0], spec, "x")?,
                    y: parse_i32(fields[1], spec, "y")?,
                    radius: parse_u32(fields[2], spec, "radius")?,
                    color: Color::parse(fields[3])?,
                    label: fields[4].to_owned(),
                }
            }
            "mosaic" => {
                let fields: Vec<&str> = rest.split(',').map(str::trim).collect();
                if fields.len() != 5 {
                    return Err(invalid_spec(spec, "expected x,y,w,h,block"));
                }
                Self::Mosaic {
                    x: parse_i32(fields[0], spec, "x")?,
                    y: parse_i32(fields[1], spec, "y")?,
                    width: parse_u32(fields[2], spec, "width")?,
                    height: parse_u32(fields[3], spec, "height")?,
                    block: parse_u32(fields[4], spec, "block")?,
                }
            }
            "highlight" => {
                let fields: Vec<&str> = rest.split(',').map(str::trim).collect();
                if fields.len() != 6 {
                    return Err(invalid_spec(spec, "expected x,y,w,h,color,alpha"));
                }
                Self::Highlight {
                    x: parse_i32(fields[0], spec, "x")?,
                    y: parse_i32(fields[1], spec, "y")?,
                    width: parse_u32(fields[2], spec, "width")?,
                    height: parse_u32(fields[3], spec, "height")?,
                    color: Color::parse(fields[4])?,
                    alpha: parse_u8(fields[5], spec, "alpha")?,
                }
            }
            "redact" => {
                let fields: Vec<&str> = rest.split(',').map(str::trim).collect();
                if fields.len() != 5 {
                    return Err(invalid_spec(spec, "expected x,y,w,h,color"));
                }
                Self::Redact {
                    x: parse_i32(fields[0], spec, "x")?,
                    y: parse_i32(fields[1], spec, "y")?,
                    width: parse_u32(fields[2], spec, "width")?,
                    height: parse_u32(fields[3], spec, "height")?,
                    color: Color::parse(fields[4])?,
                }
            }
            _ => return Err(invalid_spec(spec, "unknown annotation kind")),
        };
        annotation.validate()?;
        Ok(annotation)
    }

    pub fn validate(&self) -> Result<()> {
        let bad = |msg: &str| -> Result<()> {
            Err(RsreError::new(
                ErrorKind::Config,
                ErrorCode::InvalidConfig,
                format!("invalid annotation: {msg}"),
            ))
        };
        match self {
            Self::Rect {
                width,
                height,
                thickness,
                ..
            }
            | Self::Ellipse {
                width,
                height,
                thickness,
                ..
            } => {
                if *width == 0 || *height == 0 || *thickness == 0 || *thickness > 4096 {
                    return bad("width/height/thickness must be 1..=4096");
                }
            }
            Self::Line { thickness, .. } | Self::Arrow { thickness, .. } => {
                if *thickness == 0 || *thickness > 4096 {
                    return bad("thickness must be 1..=4096");
                }
            }
            Self::Text { text, scale, .. } => {
                if text.is_empty() || text.chars().count() > 512 {
                    return bad("text must contain 1..=512 characters");
                }
                if !(1..=16).contains(scale) {
                    return bad("text scale must be 1..=16");
                }
                if let Some(ch) = text.chars().find(|c| c.is_control()) {
                    return bad(&format!(
                        "control character U+{:04X} is not allowed in text",
                        ch as u32
                    ));
                }
            }
            Self::Number { radius, label, .. } => {
                if !(4..=512).contains(radius) {
                    return bad("number radius must be 4..=512");
                }
                if label.is_empty() || label.chars().count() > 8 {
                    return bad("number label must contain 1..=8 characters");
                }
                if let Some(ch) = label.chars().find(|c| !is_supported_char(*c)) {
                    return bad(&format!(
                        "unsupported character U+{:04X} in number label",
                        ch as u32
                    ));
                }
            }
            Self::Mosaic {
                width,
                height,
                block,
                ..
            } => {
                if *width == 0 || *height == 0 || !(1..=256).contains(block) {
                    return bad("mosaic width/height must be > 0 and block 1..=256");
                }
            }
            Self::Highlight {
                width,
                height,
                alpha,
                ..
            } => {
                if *width == 0 || *height == 0 || *alpha == 0 {
                    return bad("highlight width/height/alpha must be non-zero");
                }
            }
            Self::Redact { width, height, .. } => {
                if *width == 0 || *height == 0 {
                    return bad("redact width/height must be > 0");
                }
            }
        }
        Ok(())
    }
}

fn invalid_spec(spec: &str, reason: &str) -> RsreError {
    RsreError::new(
        ErrorKind::Config,
        ErrorCode::InvalidConfig,
        format!("invalid annotation '{spec}': {reason}"),
    )
}

fn parse_i32(value: &str, spec: &str, name: &str) -> Result<i32> {
    value
        .trim()
        .parse()
        .map_err(|_| invalid_spec(spec, &format!("{name} must be an integer")))
}

fn parse_u32(value: &str, spec: &str, name: &str) -> Result<u32> {
    value
        .trim()
        .parse()
        .map_err(|_| invalid_spec(spec, &format!("{name} must be a non-negative integer")))
}

fn parse_u8(value: &str, spec: &str, name: &str) -> Result<u8> {
    value
        .trim()
        .parse()
        .map_err(|_| invalid_spec(spec, &format!("{name} must be 0..=255")))
}

fn parse_bool(value: &str, spec: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(invalid_spec(spec, "filled must be true/false")),
    }
}

/// Apply an ordered list of annotations to a copy of `base`.
/// ASCII text uses the built-in vector font; non-ASCII text auto-discovers a system CJK font.
pub fn render_annotations(base: &RgbImage, ops: &[Annotation]) -> Result<RgbImage> {
    render_annotations_with_font(base, ops, None)
}

/// Apply annotations, optionally forcing a specific Unicode font file (FreeType builds).
pub fn render_annotations_with_font(
    base: &RgbImage,
    ops: &[Annotation],
    font_path: Option<&str>,
) -> Result<RgbImage> {
    for op in ops {
        op.validate()?;
    }
    let needs_font = font_path.is_some()
        || ops.iter().any(|op| match op {
            Annotation::Text { text, .. } => !text.is_ascii(),
            _ => false,
        });
    let mut font = if needs_font {
        Some(FontRenderer::load(font_path)?)
    } else {
        None
    };
    let mut image = base.clone();
    for op in ops {
        apply(&mut image, op, &mut font)?;
    }
    Ok(image)
}

/// Mutable annotation document with linear undo/redo history.
#[derive(Debug, Clone)]
pub struct AnnotationEditor {
    width: u32,
    height: u32,
    ops: Vec<Annotation>,
    undo: Vec<Annotation>,
    redo: Vec<Annotation>,
}

impl AnnotationEditor {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return Err(RsreError::frame("editor dimensions must be 1..=16384"));
        }
        Ok(Self {
            width,
            height,
            ops: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        })
    }

    pub fn with_ops(width: u32, height: u32, ops: Vec<Annotation>) -> Result<Self> {
        let mut editor = Self::new(width, height)?;
        for op in ops {
            editor.add(op)?;
        }
        Ok(editor)
    }

    pub fn ops(&self) -> &[Annotation] {
        &self.ops
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn add(&mut self, op: Annotation) -> Result<()> {
        op.validate()?;
        self.undo.push(op.clone());
        self.ops.push(op);
        self.redo.clear();
        Ok(())
    }

    /// Remove the most recent annotation and move it to the redo stack.
    pub fn undo_last(&mut self) -> bool {
        let Some(op) = self.ops.pop() else {
            return false;
        };
        self.undo.pop();
        self.redo.push(op);
        true
    }

    pub fn redo_last(&mut self) -> bool {
        let Some(op) = self.redo.pop() else {
            return false;
        };
        self.undo.push(op.clone());
        self.ops.push(op);
        true
    }

    /// Render the document over `base` (must match editor dimensions).
    pub fn render(&self, base: &RgbImage) -> Result<RgbImage> {
        if base.width() != self.width || base.height() != self.height {
            return Err(RsreError::frame(format!(
                "editor is {}x{} but image is {}x{}",
                self.width,
                self.height,
                base.width(),
                base.height()
            )));
        }
        render_annotations(base, &self.ops)
    }
}

#[derive(Clone, Copy)]
struct Point {
    x: f32,
    y: f32,
}

#[derive(Clone, Copy)]
struct Segment {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

#[derive(Clone, Copy)]
struct EllipseShape {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    color: Color,
    thickness: u32,
    filled: bool,
}

struct Canvas<'a> {
    width: i32,
    height: i32,
    data: &'a mut [u8],
    font: Option<&'a mut FontRenderer>,
}

impl<'a> Canvas<'a> {
    fn new(image: &'a mut RgbImage, font: Option<&'a mut FontRenderer>) -> Self {
        Self {
            width: image.width() as i32,
            height: image.height() as i32,
            data: image.data_mut(),
            font,
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: Color, alpha: u8) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height || alpha == 0 {
            return;
        }
        let p = (y as usize * self.width as usize + x as usize) * 3;
        if alpha == 255 {
            self.data[p] = color.r;
            self.data[p + 1] = color.g;
            self.data[p + 2] = color.b;
            return;
        }
        let a = alpha as u32;
        let inv = 255 - a;
        let mix =
            |src: u8, dst: u8| -> u8 { ((src as u32 * a + dst as u32 * inv + 127) / 255) as u8 };
        self.data[p] = mix(color.r, self.data[p]);
        self.data[p + 1] = mix(color.g, self.data[p + 1]);
        self.data[p + 2] = mix(color.b, self.data[p + 2]);
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: u32, h: u32, color: Color, alpha: u8) {
        if w == 0 || h == 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x as i64 + w as i64).min(self.width as i64).max(0) as i32;
        let y1 = (y as i64 + h as i64).min(self.height as i64).max(0) as i32;
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend(px, py, color, alpha);
            }
        }
    }

    fn segment_alpha(&mut self, seg: Segment, radius: f32, color: Color) {
        let Segment { x1, y1, x2, y2 } = seg;
        let mut min_x = (x1.min(x2) - radius - 1.0).floor() as i32;
        let mut max_x = (x1.max(x2) + radius + 1.0).ceil() as i32;
        let mut min_y = (y1.min(y2) - radius - 1.0).floor() as i32;
        let mut max_y = (y1.max(y2) + radius + 1.0).ceil() as i32;
        min_x = min_x.max(0);
        min_y = min_y.max(0);
        max_x = max_x.min(self.width - 1);
        max_y = max_y.min(self.height - 1);
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len2 = dx * dx + dy * dy;
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let cx = px as f32 + 0.5;
                let cy = py as f32 + 0.5;
                let t = if len2 > 0.0 {
                    (((cx - x1) * dx + (cy - y1) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let nx = x1 + t * dx;
                let ny = y1 + t * dy;
                let dist = ((cx - nx).powi(2) + (cy - ny).powi(2)).sqrt();
                let coverage = (radius + 0.5 - dist).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.blend(px, py, color, (coverage * 255.0).round() as u8);
                }
            }
        }
    }

    fn ellipse_fill_or_outline(&mut self, shape: EllipseShape) {
        let EllipseShape {
            x,
            y,
            width: w,
            height: h,
            color,
            thickness,
            filled,
        } = shape;
        let rx = w as f32 / 2.0;
        let ry = h as f32 / 2.0;
        if rx <= 0.0 || ry <= 0.0 {
            return;
        }
        let cx = x as f32 + rx;
        let cy = y as f32 + ry;
        let half = thickness as f32 / 2.0;
        let min_x = (cx - rx - 1.0).floor() as i32;
        let max_x = (cx + rx + 1.0).ceil() as i32;
        let min_y = (cy - ry - 1.0).floor() as i32;
        let max_y = (cy + ry + 1.0).ceil() as i32;
        for py in min_y..=max_y {
            if py < 0 || py >= self.height {
                continue;
            }
            for px in min_x..=max_x {
                if px < 0 || px >= self.width {
                    continue;
                }
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let fx = dx / rx;
                let fy = dy / ry;
                let q = (fx * fx + fy * fy).sqrt();
                let gx = dx / (rx * rx);
                let gy = dy / (ry * ry);
                let gq = (gx * gx + gy * gy).sqrt();
                // Signed distance to the ellipse is approximated by |q-1| / |grad q|.
                let dist = if gq > 1e-6 {
                    (q - 1.0) / gq
                } else {
                    -rx.min(ry)
                };
                let coverage = if filled {
                    (0.5 - dist).clamp(0.0, 1.0)
                } else {
                    (half + 0.5 - dist.abs()).clamp(0.0, 1.0)
                };
                if coverage > 0.0 {
                    self.blend(px, py, color, (coverage * 255.0).round() as u8);
                }
            }
        }
    }

    fn triangle(&mut self, a: Point, b: Point, c: Point, color: Color) {
        let (ax, ay, bx, by, cx, cy) = (a.x, a.y, b.x, b.y, c.x, c.y);
        let min_x = ax.min(bx).min(cx).floor() as i32 - 1;
        let mut max_x = ax.max(bx).max(cx).ceil() as i32 + 1;
        let min_y = ay.min(by).min(cy).floor() as i32 - 1;
        let mut max_y = ay.max(by).max(cy).ceil() as i32 + 1;
        let edge = |px: f32, py: f32, x1: f32, y1: f32, x2: f32, y2: f32| -> f32 {
            (px - x1) * (y2 - y1) - (py - y1) * (x2 - x1)
        };
        let area = edge(ax, ay, bx, by, cx, cy);
        if area.abs() < 1e-6 {
            return;
        }
        const SUB: usize = 4;
        let inv_area = 1.0 / area;
        let min_x = min_x.max(0);
        let min_y = min_y.max(0);
        max_x = max_x.min(self.width - 1);
        max_y = max_y.min(self.height - 1);
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let mut hits = 0usize;
                for sy in 0..SUB {
                    for sx in 0..SUB {
                        let fx = px as f32 + (sx as f32 + 0.5) / SUB as f32;
                        let fy = py as f32 + (sy as f32 + 0.5) / SUB as f32;
                        let w0 = edge(fx, fy, bx, by, cx, cy) * inv_area;
                        let w1 = edge(fx, fy, cx, cy, ax, ay) * inv_area;
                        let w2 = edge(fx, fy, ax, ay, bx, by) * inv_area;
                        if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                            hits += 1;
                        }
                    }
                }
                if hits > 0 {
                    let alpha = (hits * 255 / (SUB * SUB)) as u8;
                    self.blend(px, py, color, alpha);
                }
            }
        }
    }

    fn text_mask(&self, text: &str, scale: u32) -> (u32, u32, Vec<u8>) {
        let cell_advance = 6 * scale as i32;
        let mask_w = cell_advance * text.chars().count() as i32;
        let mask_h = 9 * scale as i32;
        let mut mask = vec![0u8; (mask_w.max(1) * mask_h.max(1)) as usize];
        if mask_w == 0 || mask_h == 0 {
            return (0, 0, mask);
        }
        let radius = ((scale as f32) * 0.45).max(0.5);
        for (index, ch) in text.chars().enumerate() {
            let Some(strokes) = glyph_strokes(ch) else {
                continue;
            };
            let ox = index as i32 * cell_advance;
            for &(x1, y1, x2, y2) in strokes {
                let p1x = ox as f32 + x1 as f32 * scale as f32 + scale as f32 * 0.5;
                let p1y = y1 as f32 * scale as f32 + scale as f32 * 0.5;
                let p2x = ox as f32 + x2 as f32 * scale as f32 + scale as f32 * 0.5;
                let p2y = y2 as f32 * scale as f32 + scale as f32 * 0.5;
                rasterize_mask_segment(
                    &mut mask,
                    mask_w as usize,
                    mask_h as usize,
                    Segment {
                        x1: p1x,
                        y1: p1y,
                        x2: p2x,
                        y2: p2y,
                    },
                    radius,
                );
            }
        }
        (mask_w as u32, mask_h as u32, mask)
    }

    fn draw_text(&mut self, x: i32, y: i32, text: &str, color: Color, scale: u32) -> Result<()> {
        if let Some(font) = self.font.as_deref_mut() {
            let mask = font.render_text(text, 7 * scale)?;
            if mask.width == 0 || mask.height == 0 {
                return Ok(());
            }
            for my in 0..mask.height as i32 {
                for mx in 0..mask.width as i32 {
                    let a = mask.data[my as usize * mask.width as usize + mx as usize];
                    if a > 0 {
                        self.blend(x + mask.offset_x + mx, y + mask.offset_y + my, color, a);
                    }
                }
            }
            return Ok(());
        }
        let (mw, mh, mask) = self.text_mask(text, scale);
        if mw == 0 || mh == 0 {
            return Ok(());
        }
        for my in 0..mh as i32 {
            for mx in 0..mw as i32 {
                let a = mask[my as usize * mw as usize + mx as usize];
                if a > 0 {
                    self.blend(x + mx, y + my, color, a);
                }
            }
        }
        Ok(())
    }

    fn draw_number(&mut self, cx: i32, cy: i32, radius: u32, color: Color, label: &str) {
        let diameter = radius.saturating_mul(2).max(1);
        self.ellipse_fill_or_outline(EllipseShape {
            x: cx - radius as i32,
            y: cy - radius as i32,
            width: diameter,
            height: diameter,
            color,
            thickness: 1,
            filled: true,
        });
        let cells = label.chars().count().max(1) as f32;
        let fit = (diameter as f32 * 1.25 / (cells * 6.0)).floor();
        let scale = (fit as u32).clamp(1, 4);
        let (mw, mh, _) = self.text_mask(label, scale);
        let glyph_h = 7 * scale;
        let _ = mh;
        let tx = cx - mw as i32 / 2;
        // Center the cap-height band (grid rows 0..=6) inside the circle.
        let ty = cy - glyph_h as i32 / 2 + scale as i32 / 2;
        let ink = if color.luminance() > 1_500_000 {
            Color::rgb(0, 0, 0)
        } else {
            Color::rgb(255, 255, 255)
        };
        self.draw_text_builtin(tx, ty, label, ink, scale);
    }

    fn draw_text_builtin(&mut self, x: i32, y: i32, text: &str, color: Color, scale: u32) {
        let (mw, mh, mask) = self.text_mask(text, scale);
        if mw == 0 || mh == 0 {
            return;
        }
        for my in 0..mh as i32 {
            for mx in 0..mw as i32 {
                let a = mask[my as usize * mw as usize + mx as usize];
                if a > 0 {
                    self.blend(x + mx, y + my, color, a);
                }
            }
        }
    }

    fn mosaic(&mut self, x: i32, y: i32, w: u32, h: u32, block: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x as i64 + w as i64).min(self.width as i64).max(0) as i32;
        let y1 = (y as i64 + h as i64).min(self.height as i64).max(0) as i32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let step = block as i32;
        let mut cy = y0;
        while cy < y1 {
            let mut cx = x0;
            while cx < x1 {
                let bx1 = (cx + step).min(x1);
                let by1 = (cy + step).min(y1);
                let mut sum = [0u64; 3];
                let mut count = 0u64;
                for py in cy..by1 {
                    for px in cx..bx1 {
                        let p = (py as usize * self.width as usize + px as usize) * 3;
                        sum[0] += self.data[p] as u64;
                        sum[1] += self.data[p + 1] as u64;
                        sum[2] += self.data[p + 2] as u64;
                        count += 1;
                    }
                }
                let avg = [
                    (sum[0] / count) as u8,
                    (sum[1] / count) as u8,
                    (sum[2] / count) as u8,
                ];
                for py in cy..by1 {
                    for px in cx..bx1 {
                        let p = (py as usize * self.width as usize + px as usize) * 3;
                        self.data[p] = avg[0];
                        self.data[p + 1] = avg[1];
                        self.data[p + 2] = avg[2];
                    }
                }
                cx = bx1;
            }
            cy = (cy + step).min(y1);
        }
    }
}

fn apply(image: &mut RgbImage, op: &Annotation, font: &mut Option<FontRenderer>) -> Result<()> {
    let mut canvas = Canvas::new(image, font.as_mut());
    match op {
        Annotation::Rect {
            x,
            y,
            width,
            height,
            color,
            thickness,
            filled,
        } => {
            if *filled {
                canvas.fill_rect(*x, *y, *width, *height, *color, 255);
            } else {
                let t = (*thickness).min(*width).min(*height);
                if *width < 2 * t || *height < 2 * t {
                    canvas.fill_rect(*x, *y, *width, *height, *color, 255);
                } else {
                    canvas.fill_rect(*x, *y, *width, t, *color, 255);
                    canvas.fill_rect(*x, *y + (*height - t) as i32, *width, t, *color, 255);
                    canvas.fill_rect(*x, *y + t as i32, t, *height - 2 * t, *color, 255);
                    canvas.fill_rect(
                        *x + (*width - t) as i32,
                        *y + t as i32,
                        t,
                        *height - 2 * t,
                        *color,
                        255,
                    );
                }
            }
        }
        Annotation::Ellipse {
            x,
            y,
            width,
            height,
            color,
            thickness,
            filled,
        } => {
            canvas.ellipse_fill_or_outline(EllipseShape {
                x: *x,
                y: *y,
                width: *width,
                height: *height,
                color: *color,
                thickness: *thickness,
                filled: *filled,
            });
        }
        Annotation::Line {
            x1,
            y1,
            x2,
            y2,
            color,
            thickness,
        } => {
            canvas.segment_alpha(
                Segment {
                    x1: *x1 as f32,
                    y1: *y1 as f32,
                    x2: *x2 as f32,
                    y2: *y2 as f32,
                },
                *thickness as f32 / 2.0,
                *color,
            );
        }
        Annotation::Arrow {
            x1,
            y1,
            x2,
            y2,
            color,
            thickness,
        } => {
            let (ax, ay, bx, by) = (*x1 as f32, *y1 as f32, *x2 as f32, *y2 as f32);
            let dx = bx - ax;
            let dy = by - ay;
            let len = (dx * dx + dy * dy).sqrt();
            if len < 0.5 {
                return Ok(());
            }
            let ux = dx / len;
            let uy = dy / len;
            let head = ((*thickness as f32) * 4.0).max(12.0).min(len * 0.55);
            let half_width = head * 0.45;
            let base_x = bx - ux * head;
            let base_y = by - uy * head;
            let px = -uy;
            let py = ux;
            canvas.segment_alpha(
                Segment {
                    x1: ax,
                    y1: ay,
                    x2: base_x,
                    y2: base_y,
                },
                *thickness as f32 / 2.0,
                *color,
            );
            canvas.triangle(
                Point { x: bx, y: by },
                Point {
                    x: base_x + px * half_width,
                    y: base_y + py * half_width,
                },
                Point {
                    x: base_x - px * half_width,
                    y: base_y - py * half_width,
                },
                *color,
            );
        }
        Annotation::Text {
            x,
            y,
            text,
            color,
            scale,
        } => {
            canvas.draw_text(*x, *y, text, *color, *scale)?;
        }
        Annotation::Number {
            x,
            y,
            radius,
            color,
            label,
        } => canvas.draw_number(*x, *y, *radius, *color, label),
        Annotation::Mosaic {
            x,
            y,
            width,
            height,
            block,
        } => canvas.mosaic(*x, *y, *width, *height, *block),
        Annotation::Highlight {
            x,
            y,
            width,
            height,
            color,
            alpha,
        } => canvas.fill_rect(*x, *y, *width, *height, *color, *alpha),
        Annotation::Redact {
            x,
            y,
            width,
            height,
            color,
        } => canvas.fill_rect(*x, *y, *width, *height, *color, 255),
    }
    Ok(())
}

fn rasterize_mask_segment(mask: &mut [u8], w: usize, h: usize, seg: Segment, radius: f32) {
    let Segment { x1, y1, x2, y2 } = seg;
    let min_x = ((x1.min(x2) - radius - 1.0).floor() as i32).max(0) as usize;
    let max_x = ((x1.max(x2) + radius + 1.0).ceil() as i32)
        .min(w as i32 - 1)
        .max(-1);
    let min_y = ((y1.min(y2) - radius - 1.0).floor() as i32).max(0) as usize;
    let max_y = ((y1.max(y2) + radius + 1.0).ceil() as i32).min(h as i32 - 1);
    if max_x < min_x as i32 || max_y < min_y as i32 {
        return;
    }
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len2 = dx * dx + dy * dy;
    for py in min_y..=max_y as usize {
        for px in min_x..=max_x as usize {
            let cx = px as f32 + 0.5;
            let cy = py as f32 + 0.5;
            let t = if len2 > 0.0 {
                (((cx - x1) * dx + (cy - y1) * dy) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let nx = x1 + t * dx;
            let ny = y1 + t * dy;
            let dist = ((cx - nx).powi(2) + (cy - ny).powi(2)).sqrt();
            let coverage = (radius + 0.5 - dist).clamp(0.0, 1.0);
            if coverage > 0.0 {
                let a = (coverage * 255.0).round() as u8;
                let slot = &mut mask[py * w + px];
                if a > *slot {
                    *slot = a;
                }
            }
        }
    }
}

fn is_supported_char(ch: char) -> bool {
    ch.is_ascii() && (ch == ' ' || glyph_strokes(ch).is_some())
}

/// Vector stroke font in a 4x6 cell (descenders use row 7).
fn glyph_strokes(ch: char) -> Option<&'static [(u8, u8, u8, u8)]> {
    match ch {
        ' ' => Some(&[]),
        'A' => Some(&[(0, 6, 2, 0), (2, 0, 4, 6), (1, 4, 3, 4)]),
        'B' => Some(&[
            (0, 6, 0, 0),
            (0, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 2),
            (4, 2, 3, 3),
            (3, 3, 0, 3),
            (3, 3, 4, 4),
            (4, 4, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 0, 6),
        ]),
        'C' => Some(&[
            (4, 1, 3, 0),
            (3, 0, 1, 0),
            (1, 0, 0, 1),
            (0, 1, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
        ]),
        'D' => Some(&[
            (0, 0, 0, 6),
            (0, 0, 2, 0),
            (2, 0, 4, 2),
            (4, 2, 4, 4),
            (4, 4, 2, 6),
            (2, 6, 0, 6),
        ]),
        'E' => Some(&[(4, 0, 0, 0), (0, 0, 0, 6), (0, 6, 4, 6), (0, 3, 3, 3)]),
        'F' => Some(&[(4, 0, 0, 0), (0, 0, 0, 6), (0, 3, 3, 3)]),
        'G' => Some(&[
            (4, 1, 3, 0),
            (3, 0, 1, 0),
            (1, 0, 0, 1),
            (0, 1, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
            (4, 5, 4, 3),
            (4, 3, 2, 3),
        ]),
        'H' => Some(&[(0, 0, 0, 6), (4, 0, 4, 6), (0, 3, 4, 3)]),
        'I' => Some(&[(1, 0, 3, 0), (2, 0, 2, 6), (1, 6, 3, 6)]),
        'J' => Some(&[
            (3, 0, 4, 0),
            (4, 0, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
        ]),
        'K' => Some(&[(0, 0, 0, 6), (4, 0, 0, 3), (0, 3, 4, 6)]),
        'L' => Some(&[(0, 0, 0, 6), (0, 6, 4, 6)]),
        'M' => Some(&[(0, 6, 0, 0), (0, 0, 2, 3), (2, 3, 4, 0), (4, 0, 4, 6)]),
        'N' => Some(&[(0, 6, 0, 0), (0, 0, 4, 6), (4, 6, 4, 0)]),
        'O' => Some(&[
            (1, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
            (0, 5, 0, 1),
            (0, 1, 1, 0),
        ]),
        'P' => Some(&[
            (0, 6, 0, 0),
            (0, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 2),
            (4, 2, 3, 3),
            (3, 3, 0, 3),
        ]),
        'Q' => Some(&[
            (1, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
            (0, 5, 0, 1),
            (0, 1, 1, 0),
            (2, 4, 4, 7),
        ]),
        'R' => Some(&[
            (0, 6, 0, 0),
            (0, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 2),
            (4, 2, 3, 3),
            (3, 3, 0, 3),
            (2, 3, 4, 6),
        ]),
        'S' => Some(&[
            (4, 1, 3, 0),
            (3, 0, 1, 0),
            (1, 0, 0, 1),
            (0, 1, 1, 2),
            (1, 2, 3, 2),
            (3, 2, 4, 3),
            (4, 3, 4, 4),
            (4, 4, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
        ]),
        'T' => Some(&[(0, 0, 4, 0), (2, 0, 2, 6)]),
        'U' => Some(&[
            (0, 0, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
            (4, 5, 4, 0),
        ]),
        'V' => Some(&[(0, 0, 2, 6), (2, 6, 4, 0)]),
        'W' => Some(&[(0, 0, 1, 6), (1, 6, 2, 3), (2, 3, 3, 6), (3, 6, 4, 0)]),
        'X' => Some(&[(0, 0, 4, 6), (4, 0, 0, 6)]),
        'Y' => Some(&[(0, 0, 2, 3), (4, 0, 2, 3), (2, 3, 2, 6)]),
        'Z' => Some(&[(0, 0, 4, 0), (4, 0, 0, 6), (0, 6, 4, 6)]),
        'a' => Some(&[
            (4, 2, 4, 6),
            (4, 3, 3, 2),
            (3, 2, 1, 2),
            (1, 2, 0, 3),
            (0, 3, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
        ]),
        'b' => Some(&[
            (0, 0, 0, 6),
            (0, 3, 1, 2),
            (1, 2, 3, 2),
            (3, 2, 4, 3),
            (4, 3, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
        ]),
        'c' => Some(&[
            (4, 3, 3, 2),
            (3, 2, 1, 2),
            (1, 2, 0, 3),
            (0, 3, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
        ]),
        'd' => Some(&[
            (4, 0, 4, 6),
            (4, 3, 3, 2),
            (3, 2, 1, 2),
            (1, 2, 0, 3),
            (0, 3, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
        ]),
        'e' => Some(&[
            (0, 4, 4, 4),
            (4, 4, 4, 3),
            (4, 3, 3, 2),
            (3, 2, 1, 2),
            (1, 2, 0, 3),
            (0, 3, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
        ]),
        'f' => Some(&[(3, 0, 2, 0), (2, 0, 1, 1), (1, 1, 1, 6), (0, 3, 3, 3)]),
        'g' => Some(&[
            (4, 2, 4, 7),
            (4, 3, 3, 2),
            (3, 2, 1, 2),
            (1, 2, 0, 3),
            (0, 3, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
            (1, 7, 3, 7),
        ]),
        'h' => Some(&[
            (0, 0, 0, 6),
            (0, 3, 1, 2),
            (1, 2, 3, 2),
            (3, 2, 4, 3),
            (4, 3, 4, 6),
        ]),
        'i' => Some(&[(2, 1, 2, 1), (2, 3, 2, 6)]),
        'j' => Some(&[(3, 1, 3, 1), (3, 3, 3, 6), (3, 6, 2, 7), (2, 7, 1, 7)]),
        'k' => Some(&[(0, 0, 0, 6), (4, 2, 0, 4), (0, 4, 4, 6)]),
        'l' => Some(&[(2, 0, 2, 6)]),
        'm' => Some(&[
            (0, 2, 0, 6),
            (0, 3, 1, 2),
            (1, 2, 2, 3),
            (2, 3, 2, 6),
            (2, 3, 3, 2),
            (3, 2, 4, 3),
            (4, 3, 4, 6),
        ]),
        'n' => Some(&[
            (0, 2, 0, 6),
            (0, 3, 1, 2),
            (1, 2, 3, 2),
            (3, 2, 4, 3),
            (4, 3, 4, 6),
        ]),
        'o' => Some(&[
            (1, 2, 3, 2),
            (3, 2, 4, 3),
            (4, 3, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
            (0, 5, 0, 3),
            (0, 3, 1, 2),
        ]),
        'p' => Some(&[
            (0, 2, 0, 7),
            (0, 3, 1, 2),
            (1, 2, 3, 2),
            (3, 2, 4, 3),
            (4, 3, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
        ]),
        'q' => Some(&[
            (4, 2, 4, 7),
            (4, 3, 3, 2),
            (3, 2, 1, 2),
            (1, 2, 0, 3),
            (0, 3, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
        ]),
        'r' => Some(&[(0, 2, 0, 6), (0, 3, 1, 2), (1, 2, 3, 2), (3, 2, 4, 3)]),
        's' => Some(&[
            (4, 3, 3, 2),
            (3, 2, 1, 2),
            (1, 2, 0, 3),
            (0, 3, 1, 4),
            (1, 4, 3, 4),
            (3, 4, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
        ]),
        't' => Some(&[(1, 0, 1, 5), (1, 5, 2, 6), (2, 6, 3, 6), (0, 2, 3, 2)]),
        'u' => Some(&[
            (0, 2, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
            (4, 2, 4, 6),
        ]),
        'v' => Some(&[(0, 2, 2, 6), (2, 6, 4, 2)]),
        'w' => Some(&[(0, 2, 1, 6), (1, 6, 2, 4), (2, 4, 3, 6), (3, 6, 4, 2)]),
        'x' => Some(&[(0, 2, 4, 6), (4, 2, 0, 6)]),
        'y' => Some(&[(0, 2, 2, 6), (4, 2, 0, 7)]),
        'z' => Some(&[(0, 2, 4, 2), (4, 2, 0, 6), (0, 6, 4, 6)]),
        '0' => Some(&[
            (1, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
            (0, 5, 0, 1),
            (0, 1, 1, 0),
            (1, 5, 3, 1),
        ]),
        '1' => Some(&[(1, 1, 2, 0), (2, 0, 2, 6), (1, 6, 3, 6)]),
        '2' => Some(&[
            (0, 1, 1, 0),
            (1, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 2),
            (4, 2, 0, 6),
            (0, 6, 4, 6),
        ]),
        '3' => Some(&[
            (0, 1, 1, 0),
            (1, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 2),
            (4, 2, 2, 3),
            (2, 3, 4, 4),
            (4, 4, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
        ]),
        '4' => Some(&[(3, 0, 0, 4), (0, 4, 4, 4), (3, 0, 3, 6)]),
        '5' => Some(&[
            (4, 0, 0, 0),
            (0, 0, 0, 3),
            (0, 3, 3, 3),
            (3, 3, 4, 4),
            (4, 4, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
        ]),
        '6' => Some(&[
            (3, 0, 1, 0),
            (1, 0, 0, 1),
            (0, 1, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
            (4, 5, 4, 4),
            (4, 4, 3, 3),
            (3, 3, 1, 3),
            (1, 3, 0, 4),
        ]),
        '7' => Some(&[(0, 0, 4, 0), (4, 0, 1, 6)]),
        '8' => Some(&[
            (1, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 2),
            (4, 2, 3, 3),
            (3, 3, 1, 3),
            (1, 3, 0, 2),
            (0, 2, 0, 1),
            (0, 1, 1, 0),
            (1, 3, 0, 4),
            (0, 4, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
            (4, 5, 4, 4),
            (4, 4, 3, 3),
        ]),
        '9' => Some(&[
            (4, 3, 3, 3),
            (3, 3, 1, 3),
            (1, 3, 0, 2),
            (0, 2, 0, 1),
            (0, 1, 1, 0),
            (1, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 4, 5),
            (4, 5, 3, 6),
            (3, 6, 1, 6),
            (1, 6, 0, 5),
        ]),
        '.' => Some(&[(2, 6, 2, 6)]),
        ',' => Some(&[(2, 6, 1, 7)]),
        ':' => Some(&[(2, 2, 2, 2), (2, 5, 2, 5)]),
        ';' => Some(&[(2, 2, 2, 2), (2, 5, 1, 7)]),
        '!' => Some(&[(2, 0, 2, 4), (2, 6, 2, 6)]),
        '?' => Some(&[
            (0, 1, 1, 0),
            (1, 0, 3, 0),
            (3, 0, 4, 1),
            (4, 1, 3, 2),
            (3, 2, 2, 2),
            (2, 2, 2, 4),
            (2, 6, 2, 6),
        ]),
        '-' => Some(&[(1, 3, 3, 3)]),
        '_' => Some(&[(0, 6, 4, 6)]),
        '+' => Some(&[(0, 3, 4, 3), (2, 1, 2, 5)]),
        '/' => Some(&[(4, 0, 0, 6)]),
        '\\' => Some(&[(0, 0, 4, 6)]),
        '(' => Some(&[
            (3, 0, 2, 1),
            (2, 1, 1, 3),
            (1, 3, 1, 4),
            (1, 4, 2, 6),
            (2, 6, 3, 7),
        ]),
        ')' => Some(&[
            (1, 0, 2, 1),
            (2, 1, 3, 3),
            (3, 3, 3, 4),
            (3, 4, 2, 6),
            (2, 6, 1, 7),
        ]),
        '[' => Some(&[(3, 0, 1, 0), (1, 0, 1, 7), (1, 7, 3, 7)]),
        ']' => Some(&[(1, 0, 3, 0), (3, 0, 3, 7), (3, 7, 1, 7)]),
        '%' => Some(&[
            (0, 6, 4, 0),
            (0, 1, 1, 1),
            (1, 1, 1, 2),
            (1, 2, 0, 2),
            (0, 2, 0, 1),
            (3, 4, 4, 4),
            (4, 4, 4, 5),
            (4, 5, 3, 5),
            (3, 5, 3, 4),
        ]),
        '#' => Some(&[(1, 0, 1, 6), (3, 0, 3, 6), (0, 2, 4, 2), (0, 4, 4, 4)]),
        '@' => Some(&[
            (3, 2, 1, 2),
            (1, 2, 0, 3),
            (0, 3, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 4),
            (4, 4, 4, 2),
            (4, 2, 2, 1),
            (2, 1, 0, 1),
        ]),
        '&' => Some(&[
            (4, 6, 1, 2),
            (1, 2, 1, 1),
            (1, 1, 2, 0),
            (2, 0, 3, 1),
            (3, 1, 1, 4),
            (1, 4, 0, 5),
            (0, 5, 1, 6),
            (1, 6, 3, 6),
            (3, 6, 4, 5),
        ]),
        '\'' => Some(&[(2, 0, 2, 1)]),
        '"' => Some(&[(1, 0, 1, 2), (3, 0, 3, 2)]),
        '*' => Some(&[(2, 1, 2, 5), (0, 2, 4, 4), (4, 2, 0, 4)]),
        '=' => Some(&[(0, 2, 4, 2), (0, 4, 4, 4)]),
        '<' => Some(&[(4, 1, 0, 3), (0, 3, 4, 5)]),
        '>' => Some(&[(0, 1, 4, 3), (4, 3, 0, 5)]),
        '^' => Some(&[(0, 2, 2, 0), (2, 0, 4, 2)]),
        '~' => Some(&[(0, 4, 1, 3), (1, 3, 3, 5), (3, 5, 4, 4)]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white(w: u32, h: u32) -> RgbImage {
        RgbImage::new(w, h, vec![255; (w * h * 3) as usize]).unwrap()
    }

    #[test]
    fn parses_color_and_specs() {
        assert_eq!(Color::parse("#FF8000").unwrap(), Color::rgb(255, 128, 0));
        assert_eq!(Color::parse("red").unwrap(), Color::rgb(255, 59, 48));
        assert!(Color::parse("12345").is_err());

        let rect = Annotation::parse("rect:10,20,30,40,#00FF00,2,true").unwrap();
        assert_eq!(
            rect,
            Annotation::Rect {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
                color: Color::rgb(0, 255, 0),
                thickness: 2,
                filled: true,
            }
        );
        let text = Annotation::parse("text:5,6,2,#112233,Hello, world!").unwrap();
        match text {
            Annotation::Text { text, .. } => assert_eq!(text, "Hello, world!"),
            _ => panic!("expected text"),
        }
        assert!(Annotation::parse("text:5,6,2,#112233,你好").is_ok());
        assert!(Annotation::parse("mosaic:0,0,0,10,4").is_err());
        assert!(Annotation::parse("bogus:1,2").is_err());
    }

    #[test]
    fn primitives_render_inside_bounds_and_clip_edges() {
        let base = white(64, 48);
        let ops = vec![
            Annotation::Rect {
                x: 4,
                y: 4,
                width: 20,
                height: 12,
                color: Color::rgb(255, 0, 0),
                thickness: 2,
                filled: false,
            },
            Annotation::Line {
                x1: -10,
                y1: 30,
                x2: 80,
                y2: 30,
                color: Color::rgb(0, 0, 255),
                thickness: 3,
            },
            Annotation::Ellipse {
                x: 30,
                y: 5,
                width: 20,
                height: 16,
                color: Color::rgb(0, 128, 0),
                thickness: 3,
                filled: true,
            },
        ];
        let out = render_annotations(&base, &ops).unwrap();
        assert_eq!(out.pixel(4, 4), Some([255, 0, 0]));
        assert_eq!(out.pixel(10, 10), Some([255, 255, 255]));
        assert_eq!(out.pixel(0, 30), Some([0, 0, 255]));
        assert_eq!(out.pixel(40, 13), Some([0, 128, 0]));
        assert_eq!(out.pixel(63, 0), Some([255, 255, 255]));
    }

    #[test]
    fn arrow_text_number_highlight_mosaic_and_redact() {
        let base = RgbImage::new(
            120,
            80,
            (0..120 * 80)
                .flat_map(|i| {
                    [
                        (i % 251) as u8,
                        ((i * 3) % 251) as u8,
                        ((i * 7) % 251) as u8,
                    ]
                })
                .collect(),
        )
        .unwrap();
        let ops = vec![
            Annotation::Arrow {
                x1: 10,
                y1: 10,
                x2: 90,
                y2: 50,
                color: Color::rgb(255, 0, 255),
                thickness: 4,
            },
            Annotation::Text {
                x: 4,
                y: 2,
                text: "RSRE 123".to_owned(),
                color: Color::rgb(255, 0, 0),
                scale: 2,
            },
            Annotation::Number {
                x: 100,
                y: 20,
                radius: 14,
                color: Color::rgb(0, 122, 255),
                label: "1".to_owned(),
            },
            Annotation::Highlight {
                x: 0,
                y: 60,
                width: 20,
                height: 10,
                color: Color::rgb(255, 255, 0),
                alpha: 128,
            },
            Annotation::Mosaic {
                x: 60,
                y: 60,
                width: 20,
                height: 10,
                block: 5,
            },
            Annotation::Redact {
                x: 90,
                y: 60,
                width: 20,
                height: 10,
                color: Color::rgb(0, 0, 0),
            },
        ];
        let out = render_annotations(&base, &ops).unwrap();
        assert_eq!(out.pixel(90, 60), Some([0, 0, 0]));
        // Highlight blends with the original pixel instead of replacing it.
        let orig = base.pixel(2, 62).unwrap();
        let got = out.pixel(2, 62).unwrap();
        assert!(got[0] > orig[0] && got[1] > orig[1]);
        // Mosaic block is flat after averaging.
        assert_eq!(out.pixel(60, 60), out.pixel(64, 64));
        // Arrow head near tip is colored.
        let mut arrow_hits = 0;
        for y in 40..60 {
            for x in 70..100 {
                let p = out.pixel(x, y).unwrap();
                if p[0] > 200 && p[1] < 100 && p[2] > 200 {
                    arrow_hits += 1;
                }
            }
        }
        assert!(arrow_hits > 5);
    }

    #[test]
    fn editor_undo_redo_and_dimension_check() {
        let base = white(32, 32);
        let mut editor = AnnotationEditor::new(32, 32).unwrap();
        assert!(!editor.undo_last());
        editor
            .add(Annotation::Rect {
                x: 2,
                y: 2,
                width: 10,
                height: 10,
                color: Color::rgb(0, 0, 0),
                thickness: 1,
                filled: true,
            })
            .unwrap();
        assert_eq!(editor.ops().len(), 1);
        let rendered = editor.render(&base).unwrap();
        assert_eq!(rendered.pixel(3, 3), Some([0, 0, 0]));
        assert!(editor.undo_last());
        assert!(!editor.can_undo());
        assert!(editor.can_redo());
        assert_eq!(
            editor.render(&base).unwrap().pixel(3, 3),
            Some([255, 255, 255])
        );
        assert!(editor.redo_last());
        assert_eq!(editor.render(&base).unwrap().pixel(3, 3), Some([0, 0, 0]));
        assert!(editor.render(&white(16, 16)).is_err());
    }
    #[test]
    fn unicode_text_uses_system_font_and_rejects_missing_font_path() {
        let base = white(320, 96);
        let op = Annotation::parse("text:12,12,4,#FF0000,中文标注 测试 2026").unwrap();
        match render_annotations(&base, std::slice::from_ref(&op)) {
            Ok(out) => {
                let red = out
                    .data()
                    .chunks_exact(3)
                    .filter(|p| p[0] > 180 && p[1] < 100 && p[2] < 100)
                    .count();
                assert!(
                    red > 200,
                    "expected rendered Chinese glyph pixels, got {red}"
                );
            }
            Err(err) => {
                assert_eq!(err.code(), ErrorCode::InvalidConfig);
                assert!(err.to_string().to_lowercase().contains("font"), "{err}");
            }
        }
        let err =
            render_annotations_with_font(&base, &[op], Some("/definitely/missing/rsre-font.ttf"))
                .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
        let bad = Annotation::parse("text:1,1,2,#FFFFFF,bad\u{0001}char").unwrap_err();
        assert_eq!(bad.code(), ErrorCode::InvalidConfig);
    }
}
