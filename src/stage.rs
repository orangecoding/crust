//! The larger animations for showing and hiding the terminal. They need more room than the window
//! has, so they play in a transparent window of their own right on top of it.
//!
//! All of this only exists while an animation runs. The compiled shaders are the exception, they
//! stay as long as the animation is selected, because compiling them would delay the first use.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadOnly, msg_send, sel};
use objc2_app_kit::*;
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, kCGColorSpaceSRGB as SRGB,
};
use objc2_foundation::*;
use objc2_metal::*;
use objc2_quartz_core::CALayer;

use crate::buffers::{Buffer, Buffers};
use crate::config::Animation;
use crate::renderer::{Texture, new_texture};
use crate::ui::rect;

/// The layout is shared with effects.metal. All lengths in pixels.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Uniforms {
    /// Upper left corner of the picture, seen from the upper left corner of the window.
    pub origin: [f32; 2],
    pub extent: [f32; 2],
    /// Size of the window.
    pub size: [f32; 2],
    /// From the upper left corner of the terminal to what is seen of it.
    pub shift: [f32; 2],
    pub top: f32,
    pub bottom: f32,
    pub corner: f32,
    /// 0 is the untouched window, 1 nothing left.
    pub t: f32,
    pub alpha: f32,
    pub seed: f32,
    /// Side of the squares the window is blown to.
    pub piece: f32,
    /// How many of them are next to each other.
    pub columns: f32,
}

impl Uniforms {
    fn pieces(&self) -> usize {
        (self.columns * (self.size[1] / self.piece).ceil()) as usize
    }
}

/// The parts the window's picture is made of, top to bottom.
pub struct Scene {
    pub tabs: Texture,
    pub terminal: Texture,
    pub status: Texture,
}

/// The shaders of one animation, ready to use.
pub struct Kit {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    kind: Animation,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
}

/// A kit that may still be in the making.
pub type Later = Arc<OnceLock<Option<Kit>>>;

impl Kit {
    /// Compiles in the background. Whoever needs the result before it is there waits for it.
    pub fn prepare(kind: Animation, device: &Retained<ProtocolObject<dyn MTLDevice>>) -> Later {
        let later = Later::default();
        let (promise, device) = (later.clone(), device.clone());
        std::thread::spawn(move || {
            promise.get_or_init(|| Kit::new(kind, device));
        });
        later
    }

    pub fn new(kind: Animation, device: Retained<ProtocolObject<dyn MTLDevice>>) -> Option<Kit> {
        let source = NSString::from_str(include_str!("effects.metal"));
        let library = device
            .newLibraryWithSource_options_error(&source, None)
            .inspect_err(|e| eprintln!("crust: {}", e.localizedDescription()))
            .ok()?;
        let (vertex, fragment) = match kind {
            Animation::None | Animation::Fade => return None,
            Animation::BlackHole => ("stage_vertex", "hole_fragment"),
            Animation::Explosion => ("piece_vertex", "piece_fragment"),
        };
        let function = |name| library.newFunctionWithName(&NSString::from_str(name));
        let descriptor = MTLRenderPipelineDescriptor::new();
        descriptor.setVertexFunction(function(vertex).as_deref());
        descriptor.setFragmentFunction(function(fragment).as_deref());
        let target = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
        target.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        target.setBlendingEnabled(true);
        target.setSourceRGBBlendFactor(MTLBlendFactor::One);
        target.setSourceAlphaBlendFactor(MTLBlendFactor::One);
        target.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        target.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        let pipeline = device
            .newRenderPipelineStateWithDescriptor_error(&descriptor)
            .inspect_err(|e| eprintln!("crust: {}", e.localizedDescription()))
            .ok()?;
        let queue = device.newCommandQueue()?;
        Some(Kit {
            device,
            queue,
            kind,
            pipeline,
        })
    }

    /// The caller commits the returned buffer.
    pub fn paint(
        &self,
        target: &ProtocolObject<dyn MTLTexture>,
        scene: &Scene,
        uniforms: &Uniforms,
    ) -> Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>> {
        let pass = MTLRenderPassDescriptor::new();
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(target));
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setStoreAction(MTLStoreAction::Store);
        attachment.setClearColor(MTLClearColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 0.0,
        });
        let commands = self.queue.commandBuffer()?;
        let encoder = commands.renderCommandEncoderWithDescriptor(&pass)?;
        let bytes = NonNull::from(uniforms).cast::<c_void>();
        let length = size_of::<Uniforms>();
        unsafe {
            encoder.setVertexBytes_length_atIndex(bytes, length, 0);
            encoder.setFragmentBytes_length_atIndex(bytes, length, 0);
            for (i, t) in [&scene.tabs, &scene.terminal, &scene.status]
                .iter()
                .enumerate()
            {
                encoder.setFragmentTexture_atIndex(Some(t), i);
            }
            encoder.setRenderPipelineState(&self.pipeline);
            let (shape, corners, count) = match self.kind {
                Animation::Explosion => (MTLPrimitiveType::TriangleStrip, 4, uniforms.pieces()),
                _ => (MTLPrimitiveType::Triangle, 3, 1),
            };
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(shape, 0, corners, count);
        }
        encoder.endEncoding();
        Some(commands)
    }
}

/// Side of the squares a window is blown to, in points. Large windows get larger ones, so that the
/// effort stays the same.
pub fn piece(width: f64, height: f64) -> f64 {
    (width * height / 30_000.0).sqrt().max(4.0)
}

const MOST_PIXELS: f64 = 4e6;

pub struct Stage {
    window: Retained<NSWindow>,
    buffers: Buffers,
    kit: Later,
    scene: Scene,
    /// The terminal's picture belongs to its view, and must stay while it is in use here.
    _terminal: Rc<Buffer>,
    uniforms: Uniforms,
    pixels: (usize, usize),
}

impl Stage {
    /// Sets the stage exactly over `window`. `terminal` is the picture of what is between the
    /// `top` and `bottom` bars, whose heights are in points. It can be higher than that, and then
    /// the upper edge hides `lift` points of it.
    pub fn new(
        kind: Animation,
        kit: &Later,
        window: &NSWindow,
        terminal: Rc<Buffer>,
        (top, bottom, lift): (f64, f64, f64),
        seed: f32,
    ) -> Option<Stage> {
        let shaders = kit.wait().as_ref()?;
        let frame = window.frame();
        let (w, h) = (frame.size.width, frame.size.height);
        // Pieces fly far, light stays close. More room than the screen has would be wasted.
        let margin = match kind {
            Animation::Explosion => (w.max(h) * 0.4).round(),
            _ => 24.0,
        };
        let wide = NSInsetRect(frame, -margin, -margin);
        let area = window
            .screen()
            .map(|s| NSIntersectionRect(wide, s.frame()))
            .filter(|r| r.size.width >= 1.0 && r.size.height >= 1.0)?;

        let scale = window.backingScaleFactor();
        let px = |length: f64| (length * scale) as f32;
        let bars = window
            .contentView()
            .and_then(|v| unsafe { v.superview() })?;
        let bar = |y: f64, height: f64| {
            picture(
                &shaders.device,
                &bars,
                rect(0.0, y, w, height.max(1.0)),
                scale,
            )
        };
        let scene = Scene {
            tabs: bar(h - top, top)?,
            terminal: terminal.texture.clone(),
            status: bar(0.0, bottom)?,
        };
        let uniforms = Uniforms {
            origin: [
                px(area.origin.x - frame.origin.x),
                px(frame.origin.y + h - area.origin.y - area.size.height),
            ],
            extent: [px(area.size.width), px(area.size.height)],
            size: [px(w), px(h)],
            shift: [0.0, px(lift)],
            top: px(top),
            bottom: px(bottom),
            corner: px(corner_radius(&bars)),
            t: 0.0,
            alpha: 1.0,
            seed,
            piece: px(piece(w, h)),
            columns: (w / piece(w, h)).ceil() as f32,
        };

        let overlay = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(window.mtm()),
                area,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { overlay.setReleasedWhenClosed(false) };
        overlay.setOpaque(false);
        overlay.setBackgroundColor(Some(&NSColor::clearColor()));
        overlay.setHasShadow(false);
        overlay.setIgnoresMouseEvents(true);
        overlay.setAnimationBehavior(NSWindowAnimationBehavior::None);
        overlay.setLevel(NSFloatingWindowLevel);
        // The app is already hidden while the animation still plays, so that the keyboard is back
        // with the app before right away.
        overlay.setCanHide(false);
        overlay.setCollectionBehavior(
            NSWindowCollectionBehavior::Transient | NSWindowCollectionBehavior::IgnoresCycle,
        );
        let layer = CALayer::new();
        let root = overlay.contentView()?;
        root.setLayer(Some(&layer));
        root.setWantsLayer(true);
        // Everything is in motion, so a large picture can do with less detail than the screen has.
        // That saves half of the memory, and keeps the motion smooth.
        let all = area.size.width * area.size.height * scale * scale;
        let detail = scale * (MOST_PIXELS / all).sqrt().min(1.0);
        let pixels = |length: f64| (length * detail).round().max(1.0) as usize;
        Some(Stage {
            window: overlay,
            buffers: Buffers::new(layer),
            kit: kit.clone(),
            scene,
            _terminal: terminal,
            uniforms,
            pixels: (pixels(area.size.width), pixels(area.size.height)),
        })
    }

    /// Shows the moment `t`. Leaves out a frame if macOS is still busy with the ones before.
    pub fn draw(&mut self, t: f64, alpha: f64) {
        let Some(kit) = self.kit.get().and_then(Option::as_ref) else {
            return;
        };
        let Some(buffer) = self.buffers.free(&kit.device, self.pixels) else {
            return;
        };
        (self.uniforms.t, self.uniforms.alpha) = (t as f32, alpha as f32);
        if let Some(commands) = kit.paint(&buffer.texture, &self.scene, &self.uniforms) {
            commands.commit();
            commands.waitUntilCompleted();
            self.buffers.show(buffer);
        }
        if !self.window.isVisible() {
            self.window.orderFrontRegardless();
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.window.orderOut(None);
        self.buffers.clear();
        self.window.close();
    }
}

/// Has a part of a view drawn into a texture.
fn picture(
    device: &ProtocolObject<dyn MTLDevice>,
    view: &NSView,
    area: NSRect,
    scale: f64,
) -> Option<Texture> {
    let rep = view.bitmapImageRepForCachingDisplayInRect(area)?;
    view.cacheDisplayInRect_toBitmapImageRep(area, &rep);
    let image = rep.CGImage()?;
    let pixels = |length: f64| (length * scale).round().max(1.0) as usize;
    let (w, h) = (pixels(area.size.width), pixels(area.size.height));
    let mut data = vec![0u8; w * h * 4];
    let space = CGColorSpace::with_name(Some(unsafe { SRGB }));
    // Premultiplied alpha first in little endian order, which is BGRA.
    let context = unsafe {
        CGBitmapContextCreate(
            data.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            space.as_deref(),
            2 | 2 << 12,
        )
    }?;
    CGContext::draw_image(
        Some(&context),
        rect(0.0, 0.0, w as f64, h as f64),
        Some(&image),
    );
    drop(context);
    Some(upload(device, w, h, &data))
}

/// A texture with these BGRA pixels.
pub fn upload(device: &ProtocolObject<dyn MTLDevice>, w: usize, h: usize, data: &[u8]) -> Texture {
    assert_eq!(data.len(), w * h * 4);
    let usage = MTLTextureUsage::ShaderRead;
    let texture = new_texture(device, MTLPixelFormat::BGRA8Unorm, w, h, usage);
    let region = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width: w,
            height: h,
            depth: 1,
        },
    };
    let start = NonNull::from(data).cast();
    unsafe {
        texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, start, w * 4);
    }
    texture
}

/// How round the window's corners are, which changes from one macOS to the next.
fn corner_radius(frame_view: &NSView) -> f64 {
    if frame_view.respondsToSelector(sel!(_cornerRadius)) {
        unsafe { msg_send![frame_view, _cornerRadius] }
    } else {
        10.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (usize, usize) = (320, 240);
    const MARGIN: usize = 20;

    /// BGRA pixels of a moment, for a window with bars of 20 pixels and a margin around it.
    fn moment(kind: Animation, t: f32) -> impl Fn(usize, usize) -> [u8; 4] {
        let device = MTLCreateSystemDefaultDevice().unwrap();
        let (w, h) = SIZE;
        let plain = |h: usize, color: [u8; 4]| upload(&device, w, h, &color.repeat(w * h));
        let scene = Scene {
            tabs: plain(20, [10, 20, 30, 255]),
            terminal: plain(h - 40, [90, 60, 40, 200]),
            status: plain(20, [30, 20, 10, 255]),
        };
        let (wide, high) = (w + 2 * MARGIN, h + 2 * MARGIN);
        let uniforms = Uniforms {
            origin: [-(MARGIN as f32); 2],
            extent: [wide as f32, high as f32],
            size: [w as f32, h as f32],
            shift: [0.0; 2],
            top: 20.0,
            bottom: 20.0,
            corner: 12.0,
            t,
            alpha: 1.0,
            seed: 1.0,
            piece: 7.0,
            columns: (w as f32 / 7.0).ceil(),
        };
        let usage = MTLTextureUsage::RenderTarget;
        let target = new_texture(&device, MTLPixelFormat::BGRA8Unorm, wide, high, usage);
        let kit = Kit::new(kind, device).expect("the shaders compile");
        let commands = kit.paint(&target, &scene, &uniforms).unwrap();
        commands.commit();
        commands.waitUntilCompleted();
        let mut pixels = vec![[0u8; 4]; wide * high];
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize {
                width: wide,
                height: high,
                depth: 1,
            },
        };
        let start = NonNull::new(pixels.as_mut_ptr().cast()).unwrap();
        unsafe {
            target.getBytes_bytesPerRow_fromRegion_mipmapLevel(start, wide * 4, region, 0);
        }
        move |x, y| pixels[y * wide + x]
    }

    #[test]
    fn animations_begin_with_the_window_and_leave_nothing() {
        let (w, h) = SIZE;
        for kind in Animation::ALL.into_iter().filter(|k| k.is_staged()) {
            let first = moment(kind, 0.0);
            let near = |x: usize, y: usize, color: [u8; 4]| {
                let got = first(MARGIN + x, MARGIN + y);
                let same = got.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 1);
                assert!(same, "{kind:?} at {x},{y}: {got:?} instead of {color:?}");
            };
            for x in [15, w / 3, w / 2, w - 16] {
                near(x, 10, [10, 20, 30, 255]);
                near(x, h / 2, [90, 60, 40, 200]);
                near(x, h - 10, [30, 20, 10, 255]);
            }
            for (x, y) in (20..w - 20).flat_map(|x| (21..h - 21).map(move |y| (x, y))) {
                near(x, y, [90, 60, 40, 200]);
            }
            assert_eq!(first(5, 5), [0; 4], "nothing around the window");
            assert_eq!(first(MARGIN, MARGIN), [0; 4], "round corners");

            let middle = moment(kind, 0.4);
            assert_ne!(middle(MARGIN + w / 2, MARGIN + h / 2), [90, 60, 40, 200]);

            let last = moment(kind, 1.0);
            for (x, y) in (0..w)
                .step_by(7)
                .flat_map(|x| (0..h).step_by(7).map(move |y| (x, y)))
            {
                let rest = last(MARGIN + x, MARGIN + y);
                assert!(
                    rest.iter().all(|v| *v <= 4),
                    "{kind:?} at {x},{y}: {rest:?}"
                );
            }
        }
    }
}
