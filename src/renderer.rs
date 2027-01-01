//! Turns the terminal grid into rectangles and has Metal draw them in a single call.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem;
use std::ptr::NonNull;
use std::sync::Mutex;
use std::thread::JoinHandle;

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Point;
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSString, ns_string};
use objc2_metal::*;
use unicode_width::UnicodeWidthChar;

use crate::font::FontSet;
use crate::syntax::Page;
use crate::theme::{Rgb, Theme};

pub type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

const SOLID: u32 = 0;
const MASK: u32 = 1;
const IMAGE: u32 = 2;
const CURL: u32 = 3;

/// One rectangle in pixels. The layout is shared with shaders.metal.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Quad {
    pos: [f32; 2],
    size: [f32; 2],
    uv: [f32; 2],
    color: [u8; 4],
    kind: u32,
}

/// Everything besides the grid that decides what a frame looks like.
pub struct Look<'a> {
    pub theme: &'a Theme,
    /// Opacity of the default background, 0 to 1. Colored backgrounds are always solid.
    pub opacity: f64,
    pub focused: bool,
    /// Text of an unfinished dead key or input method sequence, shown at the cursor.
    pub marked: &'a str,
    /// Space between the view's edge and the grid, in pixels.
    pub padding: (f32, f32),
    /// First and last cell of the link under the pointer.
    pub link: Option<(Point, Point)>,
    /// First and last cells of what a search has found, from top to bottom.
    pub found: &'a [(Point, Point)],
    /// Whether code in nano gets colors.
    pub color_code: bool,
}

#[derive(PartialEq, Eq, Hash)]
struct GlyphKey {
    c: char,
    marks: Option<Box<[char]>>,
    bold: bool,
    italic: bool,
    wide: bool,
}

#[derive(Clone, Copy)]
struct Glyph {
    uv: [f32; 2],
    size: [f32; 2],
    offset: [f32; 2],
    kind: u32,
}

/// Places bitmaps in rows, left to right and top to bottom.
struct Shelf {
    size: usize,
    x: usize,
    y: usize,
    row: usize,
}

impl Shelf {
    fn new(size: usize) -> Shelf {
        Shelf {
            size,
            x: 0,
            y: 0,
            row: 0,
        }
    }

    fn place(&mut self, w: usize, h: usize) -> Option<(usize, usize)> {
        if self.x + w > self.size {
            (self.x, self.y, self.row) = (0, self.y + self.row, 0);
        }
        if w > self.size || self.y + h > self.size {
            return None;
        }
        let at = (self.x, self.y);
        self.x += w;
        self.row = self.row.max(h);
        Some(at)
    }
}

struct Atlas {
    texture: Texture,
    shelf: Shelf,
    bytes: usize,
    full: bool,
}

/// Sizes to start with. Many terminals never show a colored glyph, so there is no room for them
/// until the first one comes up.
const MASKS: usize = 512;
const IMAGES: usize = 1;

impl Atlas {
    fn new(device: &ProtocolObject<dyn MTLDevice>, size: usize, colored: bool) -> Atlas {
        let format = if colored {
            MTLPixelFormat::BGRA8Unorm
        } else {
            MTLPixelFormat::R8Unorm
        };
        let texture = new_texture(device, format, size, size, MTLTextureUsage::ShaderRead);
        Atlas {
            texture,
            shelf: Shelf::new(size),
            bytes: if colored { 4 } else { 1 },
            full: false,
        }
    }

    fn add(&mut self, w: usize, h: usize, data: &[u8]) -> Option<[f32; 2]> {
        let (x, y) = self.shelf.place(w, h)?;
        let region = MTLRegion {
            origin: MTLOrigin { x, y, z: 0 },
            size: MTLSize {
                width: w,
                height: h,
                depth: 1,
            },
        };
        unsafe {
            self.texture
                .replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                    region,
                    0,
                    NonNull::new(data.as_ptr().cast_mut().cast()).unwrap(),
                    w * self.bytes,
                );
        }
        Some([x as f32, y as f32])
    }
}

struct Gpu {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
}

static EARLY: Mutex<Option<JoinHandle<Result<Gpu, String>>>> = Mutex::new(None);

/// Opens the GPU in the background, which takes about half of the time the app needs to start. The
/// first renderer picks it up.
pub fn warm_up() {
    *EARLY.lock().expect("nobody panics here") = Some(std::thread::spawn(Gpu::open));
}

pub struct Renderer {
    gpu: Gpu,
    pub fonts: FontSet,
    glyphs: HashMap<GlyphKey, Option<Glyph>>,
    masks: Atlas,
    images: Atlas,
    quads: Vec<Quad>,
    text: Vec<Quad>,
    /// What is behind all of it in the prepared frame.
    background: Rgb,
}

impl Gpu {
    fn open() -> Result<Gpu, String> {
        let device = MTLCreateSystemDefaultDevice().ok_or("this Mac has no Metal device")?;
        let queue = device.newCommandQueue().ok_or("no Metal command queue")?;
        let source = NSString::from_str(include_str!("shaders.metal"));
        let library = device
            .newLibraryWithSource_options_error(&source, None)
            .map_err(|e| e.localizedDescription().to_string())?;

        let descriptor = MTLRenderPipelineDescriptor::new();
        descriptor.setVertexFunction(
            library
                .newFunctionWithName(ns_string!("quad_vertex"))
                .as_deref(),
        );
        descriptor.setFragmentFunction(
            library
                .newFunctionWithName(ns_string!("quad_fragment"))
                .as_deref(),
        );
        let target = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
        target.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        target.setBlendingEnabled(true);
        target.setSourceRGBBlendFactor(MTLBlendFactor::One);
        target.setSourceAlphaBlendFactor(MTLBlendFactor::One);
        target.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        target.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        let pipeline = device
            .newRenderPipelineStateWithDescriptor_error(&descriptor)
            .map_err(|e| e.localizedDescription().to_string())?;

        let gpu = Gpu {
            device,
            queue,
            pipeline,
        };
        gpu.rehearse();
        Ok(gpu)
    }

    /// Draws something nobody sees. The driver sets a lot up with the first drawing, and here that
    /// does not hold up the first visible one.
    fn rehearse(&self) {
        let (format, usage) = (MTLPixelFormat::BGRA8Unorm, MTLTextureUsage::RenderTarget);
        let target = new_texture(&self.device, format, 16, 16, usage);
        let pass = MTLRenderPassDescriptor::new();
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(&target));
        attachment.setLoadAction(MTLLoadAction::Clear);
        if let Some(commands) = self.queue.commandBuffer() {
            if let Some(encoder) = commands.renderCommandEncoderWithDescriptor(&pass) {
                encoder.setRenderPipelineState(&self.pipeline);
                encoder.endEncoding();
            }
            commands.commit();
            commands.waitUntilCompleted();
        }
    }
}

impl Renderer {
    pub fn new(fonts: FontSet) -> Result<Renderer, String> {
        let early = EARLY.lock().expect("nobody panics here").take();
        let gpu = early
            .and_then(|t| t.join().ok())
            .unwrap_or_else(Gpu::open)?;
        Ok(Renderer {
            masks: Atlas::new(&gpu.device, MASKS, false),
            images: Atlas::new(&gpu.device, IMAGES, true),
            gpu,
            fonts,
            glyphs: HashMap::new(),
            quads: Vec::new(),
            text: Vec::new(),
            background: Theme::GLAS.bg,
        })
    }

    pub fn device(&self) -> &Retained<ProtocolObject<dyn MTLDevice>> {
        &self.gpu.device
    }

    pub fn set_fonts(&mut self, fonts: FontSet) {
        self.fonts = fonts;
        self.reset_atlases(MASKS, IMAGES);
    }

    /// Starts over with empty textures. The old ones stay alive until the GPU is done with them.
    fn reset_atlases(&mut self, masks: usize, images: usize) {
        self.glyphs.clear();
        self.masks = Atlas::new(&self.gpu.device, masks, false);
        self.images = Atlas::new(&self.gpu.device, images, true);
    }

    /// Lays out the visible part of the terminal. Nothing is drawn yet, so the caller can release
    /// the terminal before waiting for the GPU.
    pub fn prepare<T: EventListener>(&mut self, term: &Term<T>, look: &Look) {
        self.layout(term, look);
        // A screen full of emoji needs more than one step.
        while self.masks.full || self.images.full {
            let grow = |a: &Atlas| match a.shelf.size {
                size if a.full => (size * 2).clamp(256, 4096),
                size => size,
            };
            let before = (self.masks.shelf.size, self.images.shelf.size);
            let sizes = (grow(&self.masks), grow(&self.images));
            self.reset_atlases(sizes.0, sizes.1);
            self.layout(term, look);
            if sizes == before {
                // More than this does not fit.
                break;
            }
        }
    }

    fn layout<T: EventListener>(&mut self, term: &Term<T>, look: &Look) {
        self.quads.clear();
        self.text.clear();
        let (cw, ch) = (self.fonts.cell_width as f32, self.fonts.cell_height as f32);
        let (px, py) = look.padding;
        let content = term.renderable_content();
        let theme = &in_use(look.theme, content.colors);
        self.background = theme.bg;
        let offset = content.display_offset as i32;
        let cursor = content.cursor;
        let cursor_row = cursor.point.line.0 + offset;
        let code = look.color_code.then(|| Page::new(term)).flatten();
        let (found, chosen) = theme.found();

        for item in content.display_iter {
            let cell: &Cell = item.cell;
            let flags = cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let cells = if flags.contains(Flags::WIDE_CHAR) {
                2.0
            } else {
                1.0
            };
            let x = px + item.point.column.0 as f32 * cw;
            let y = py + (item.point.line.0 + offset) as f32 * ch;

            let mut fg = resolve(cell.fg, content.colors, theme);
            if let Some(code) = &code
                && cell.fg == Color::Named(NamedColor::Foreground)
                && !flags.contains(Flags::INVERSE)
                && let Some(kind) = code.kind(item.point.line.0 as usize, item.point.column.0)
            {
                fg = kind.color(theme);
            }
            let mut bg = (cell.bg != Color::Named(NamedColor::Background))
                .then(|| resolve(cell.bg, content.colors, theme));
            if flags.contains(Flags::DIM) {
                fg = theme.dim(fg);
            }
            if flags.contains(Flags::INVERSE) {
                let back = bg.unwrap_or(theme.bg);
                bg = Some(fg);
                fg = back;
            }
            let is_selected = content
                .selection
                .is_some_and(|s| s.contains_cell(&item, cursor.point, cursor.shape));
            let next = look.found.partition_point(|(_, end)| *end < item.point);
            let is_found = look.found.get(next).is_some_and(|f| f.0 <= item.point);
            match (is_found, is_selected) {
                (true, true) => {
                    bg = Some(chosen);
                    fg = Theme::text_on(chosen);
                }
                (true, false) => bg = Some(found),
                (false, true) => bg = Some(theme.selection),
                (false, false) => {}
            }

            let on_cursor = item.point == cursor.point && look.marked.is_empty();
            if on_cursor && cursor.shape == CursorShape::Block && look.focused {
                bg = Some(content.colors[NamedColor::Cursor].map_or(theme.cursor, rgb));
                fg = theme.bg;
            }
            if let Some(bg) = bg {
                self.background(x, y, cells * cw, ch, bg);
            }

            if flags.contains(Flags::HIDDEN) {
                continue;
            }
            if cell.c != ' ' || cell.zerowidth().is_some() {
                let key = GlyphKey {
                    c: cell.c,
                    marks: cell.zerowidth().map(Into::into),
                    bold: flags.contains(Flags::BOLD),
                    italic: flags.contains(Flags::ITALIC),
                    wide: cells > 1.0,
                };
                self.glyph(key, x, y, fg);
            }
            if flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT) {
                let line = cell
                    .underline_color()
                    .map_or(fg, |c| resolve(c, content.colors, theme));
                self.decoration(flags, x, y, cells * cw, line, fg);
            }
            if look
                .link
                .is_some_and(|(start, end)| (start..=end).contains(&item.point))
            {
                self.decoration(Flags::UNDERLINE, x, y, cells * cw, fg, fg);
            }
        }

        let visible = cursor_row >= 0 && (cursor_row as usize) < term.screen_lines();
        if !visible {
            return;
        }
        let x = px + cursor.point.column.0 as f32 * cw;
        let y = py + cursor_row as f32 * ch;
        if !look.marked.is_empty() {
            self.marked_text(look.marked, x, y, theme);
        } else {
            let color = content.colors[NamedColor::Cursor].map_or(theme.cursor, rgb);
            let wide = term.grid()[cursor.point].flags.contains(Flags::WIDE_CHAR);
            self.cursor(
                cursor.shape,
                look.focused,
                x,
                y,
                if wide { 2.0 * cw } else { cw },
                color,
            );
        }
    }

    /// Adds a background, extending the previous one if the two belong together.
    fn background(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgb) {
        if let Some(last) = self.quads.last_mut() {
            let touches = last.pos[1] == y && last.pos[0] + last.size[0] == x;
            if touches && last.color == bytes(color) {
                last.size[0] += w;
                return;
            }
        }
        self.quads.push(solid(x, y, w, h, color));
    }

    fn glyph(&mut self, key: GlyphKey, x: f32, y: f32, color: Rgb) {
        let glyph = match self.glyphs.get(&key) {
            Some(g) => *g,
            None => {
                let g = self.render_glyph(&key);
                self.glyphs.insert(key, g);
                g
            }
        };
        if let Some(g) = glyph {
            self.text.push(Quad {
                pos: [x + g.offset[0], y + g.offset[1]],
                size: g.size,
                uv: g.uv,
                color: bytes(color),
                kind: g.kind,
            });
        }
    }

    fn render_glyph(&mut self, key: &GlyphKey) -> Option<Glyph> {
        let mut text = String::from(key.c);
        text.extend(key.marks.iter().flatten());
        let cells = if key.wide { 2 } else { 1 };
        let b = self.fonts.render(&text, key.bold, key.italic, cells)?;
        let atlas = if b.colored {
            &mut self.images
        } else {
            &mut self.masks
        };
        let Some(uv) = atlas.add(b.width, b.height, &b.data) else {
            // At the largest size a glyph that finds no room is left out for this frame.
            atlas.full |= atlas.shelf.size < 4096 || atlas.shelf.y > 0;
            return None;
        };
        Some(Glyph {
            uv,
            size: [b.width as f32, b.height as f32],
            offset: [b.left as f32, b.top as f32],
            kind: if b.colored { IMAGE } else { MASK },
        })
    }

    fn decoration(&mut self, flags: Flags, x: f32, y: f32, w: f32, line: Rgb, fg: Rgb) {
        let t = self.fonts.underline as f32;
        let ch = self.fonts.cell_height as f32;
        let top = y + self.fonts.underline_top() as f32;
        if flags.contains(Flags::STRIKEOUT) {
            self.text
                .push(solid(x, y + self.fonts.strikeout_top() as f32, w, t, fg));
        }
        if flags.contains(Flags::UNDERCURL) {
            let mut q = solid(x, (y + ch - 4.0 * t).min(top - t), w, 4.0 * t, line);
            (q.uv, q.kind) = ([x, 0.0], CURL);
            self.text.push(q);
        } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
            self.text.push(solid(x, top - t, w, t, line));
            self.text.push(solid(x, top + t, w, t, line));
        } else if flags.intersects(Flags::DOTTED_UNDERLINE | Flags::DASHED_UNDERLINE) {
            let n = if flags.contains(Flags::DOTTED_UNDERLINE) {
                4.0
            } else {
                2.0
            };
            let step = w / n;
            for i in 0..n as usize {
                self.text.push(solid(
                    x + (i as f32 + 0.25) * step,
                    top,
                    step / 2.0,
                    t,
                    line,
                ));
            }
        } else if flags.contains(Flags::UNDERLINE) {
            self.text.push(solid(x, top, w, t, line));
        }
    }

    fn cursor(&mut self, shape: CursorShape, focused: bool, x: f32, y: f32, w: f32, color: Rgb) {
        let h = self.fonts.cell_height as f32;
        let t = (self.fonts.underline as f32).max(2.0);
        let mut add = |x, y, w, h| self.text.push(solid(x, y, w, h, color));
        match shape {
            CursorShape::Hidden => {}
            // Already part of the cell's background.
            CursorShape::Block if focused => {}
            CursorShape::Beam if focused => add(x, y, t, h),
            CursorShape::Underline if focused => add(x, y + h - t, w, t),
            _ => {
                add(x, y, w, 1.0);
                add(x, y + h - 1.0, w, 1.0);
                add(x, y + 1.0, 1.0, h - 2.0);
                add(x + w - 1.0, y + 1.0, 1.0, h - 2.0);
            }
        }
    }

    fn marked_text(&mut self, text: &str, mut x: f32, y: f32, theme: &Theme) {
        let (cw, ch) = (self.fonts.cell_width as f32, self.fonts.cell_height as f32);
        let top = y + self.fonts.underline_top() as f32;
        let t = self.fonts.underline as f32;
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            // The same widths as in the grid, where the text ends up. Accents belong to the letter.
            let wide = match c.width() {
                Some(1) => false,
                Some(2) => true,
                _ => continue,
            };
            let marks = std::iter::from_fn(|| chars.next_if(|c| c.width() == Some(0)));
            let marks: Box<[char]> = marks.collect();
            let w = if wide { 2.0 * cw } else { cw };
            self.text.push(solid(x, y, w, ch, theme.bg));
            self.glyph(
                GlyphKey {
                    c,
                    marks: (!marks.is_empty()).then_some(marks),
                    bold: false,
                    italic: false,
                    wide,
                },
                x,
                y,
                theme.fg,
            );
            self.text.push(solid(x, top, w, t, theme.fg));
            x += w;
        }
    }

    /// Draws the prepared frame. The caller presents and commits the returned buffer.
    pub fn paint(
        &self,
        target: &ProtocolObject<dyn MTLTexture>,
        look: &Look,
    ) -> Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>> {
        let a = look.opacity;
        let part = |v: u8| v as f64 / 255.0 * a;
        let Rgb(r, g, b) = self.background;

        let pass = MTLRenderPassDescriptor::new();
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(target));
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setStoreAction(MTLStoreAction::Store);
        attachment.setClearColor(MTLClearColor {
            red: part(r),
            green: part(g),
            blue: part(b),
            alpha: a,
        });

        let commands = self.gpu.queue.commandBuffer()?;
        let encoder = commands.renderCommandEncoderWithDescriptor(&pass)?;
        let count = self.quads.len() + self.text.len();
        if count > 0 {
            let length = count * mem::size_of::<Quad>();
            let buffer = self
                .gpu
                .device
                .newBufferWithLength_options(length, MTLResourceOptions::StorageModeShared)?;
            let mut viewport = [target.width() as f32, target.height() as f32];
            unsafe {
                // Backgrounds first, so that glyphs may reach into neighboring cells.
                let out = buffer.contents().cast::<Quad>().as_ptr();
                out.copy_from_nonoverlapping(self.quads.as_ptr(), self.quads.len());
                out.add(self.quads.len())
                    .copy_from_nonoverlapping(self.text.as_ptr(), self.text.len());

                encoder.setRenderPipelineState(&self.gpu.pipeline);
                encoder.setVertexBuffer_offset_atIndex(Some(&buffer), 0, 0);
                encoder.setVertexBytes_length_atIndex(
                    NonNull::from(&mut viewport).cast::<c_void>(),
                    mem::size_of_val(&viewport),
                    1,
                );
                encoder.setFragmentTexture_atIndex(Some(&self.masks.texture), 0);
                encoder.setFragmentTexture_atIndex(Some(&self.images.texture), 1);
                encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                    count,
                );
            }
        }
        encoder.endEncoding();
        Some(commands)
    }

    /// Renders into memory and returns BGRA pixels, top row first.
    pub fn snapshot<T: EventListener>(
        &mut self,
        term: &Term<T>,
        look: &Look,
        width: usize,
        height: usize,
    ) -> Option<Vec<u8>> {
        self.prepare(term, look);
        let usage = MTLTextureUsage::RenderTarget;
        let target = new_texture(
            &self.gpu.device,
            MTLPixelFormat::BGRA8Unorm,
            width,
            height,
            usage,
        );
        let commands = self.paint(&target, look)?;
        commands.commit();
        commands.waitUntilCompleted();

        let mut pixels = vec![0u8; width * height * 4];
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize {
                width,
                height,
                depth: 1,
            },
        };
        unsafe {
            target.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                NonNull::new(pixels.as_mut_ptr().cast())?,
                width * 4,
                region,
                0,
            );
        }
        Some(pixels)
    }
}

pub fn new_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    format: MTLPixelFormat,
    width: usize,
    height: usize,
    usage: MTLTextureUsage,
) -> Texture {
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format, width, height, false,
        )
    };
    descriptor.setUsage(usage);
    descriptor.setStorageMode(MTLStorageMode::Shared);
    device
        .newTextureWithDescriptor(&descriptor)
        .expect("Metal is out of memory")
}

fn bytes(c: Rgb) -> [u8; 4] {
    [c.0, c.1, c.2, 255]
}

fn solid(x: f32, y: f32, w: f32, h: f32, color: Rgb) -> Quad {
    Quad {
        pos: [x, y],
        size: [w, h],
        uv: [0.0; 2],
        color: bytes(color),
        kind: SOLID,
    }
}

fn rgb(c: alacritty_terminal::vte::ansi::Rgb) -> Rgb {
    Rgb(c.r, c.g, c.b)
}

/// The theme with the colors that a program has asked for instead.
fn in_use(theme: &Theme, overrides: &Colors) -> Theme {
    let color = |name: NamedColor, usual| overrides[name].map_or(usual, rgb);
    Theme {
        fg: color(NamedColor::Foreground, theme.fg),
        bg: color(NamedColor::Background, theme.bg),
        ..theme.clone()
    }
}

/// Looks a color up. Programs can redefine palette entries, those take precedence.
fn resolve(color: Color, overrides: &Colors, theme: &Theme) -> Rgb {
    let index = match color {
        Color::Spec(c) => return rgb(c),
        Color::Named(n) => n as usize,
        Color::Indexed(i) => i as usize,
    };
    overrides[index].map_or_else(|| theme.indexed(index), rgb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_never_overlaps_and_reports_when_full() {
        let mut shelf = Shelf::new(100);
        let mut taken: Vec<(usize, usize, usize, usize)> = Vec::new();
        for i in 0.. {
            let (w, h) = (10 + i % 7, 12 + i % 5);
            let Some((x, y)) = shelf.place(w, h) else {
                break;
            };
            assert!(x + w <= 100 && y + h <= 100);
            for &(ox, oy, ow, oh) in &taken {
                assert!(x >= ox + ow || ox >= x + w || y >= oy + oh || oy >= y + h);
            }
            taken.push((x, y, w, h));
        }
        assert!(taken.len() > 30);
        assert_eq!(Shelf::new(100).place(101, 5), None);
    }

    #[test]
    fn quad_matches_the_shader_layout() {
        assert_eq!(mem::size_of::<Quad>(), 32);
        assert_eq!(mem::offset_of!(Quad, color), 24);
    }
}
