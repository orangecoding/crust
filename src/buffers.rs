//! The buffers the terminal is drawn into. Each one is as large as the window, several megabytes,
//! which makes them the biggest piece of memory the app needs.
//!
//! CAMetalLayer would manage them on its own, but it keeps up to three for as long as the window
//! exists. Here there is one while nothing changes, and none while the window is hidden.

use std::rc::Rc;

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_foundation::{NSDictionary, NSNumber};
use objc2_io_surface::*;
use objc2_metal::*;
use objc2_quartz_core::{CALayer, CATransaction};

/// One on screen, one the window server may still be reading, one to draw into.
const MOST: usize = 3;

pub struct Buffer {
    surface: Retained<IOSurface>,
    pub texture: Retained<ProtocolObject<dyn MTLTexture>>,
    size: (usize, usize),
}

impl Buffer {
    fn new(device: &ProtocolObject<dyn MTLDevice>, size: (usize, usize)) -> Option<Buffer> {
        let number = |n: usize| NSNumber::new_usize(n);
        let surface = unsafe {
            let properties = NSDictionary::<IOSurfacePropertyKey, AnyObject>::from_slices(
                &[
                    IOSurfacePropertyKeyWidth,
                    IOSurfacePropertyKeyHeight,
                    IOSurfacePropertyKeyBytesPerElement,
                    IOSurfacePropertyKeyPixelFormat,
                ],
                &[
                    number(size.0).as_ref(),
                    number(size.1).as_ref(),
                    number(4).as_ref(),
                    number(u32::from_be_bytes(*b"BGRA") as usize).as_ref(),
                ],
            );
            IOSurface::initWithProperties(IOSurface::alloc(), &properties)?
        };
        // SAFETY: IOSurface and IOSurfaceRef are two names for the same object.
        let raw: &IOSurfaceRef = unsafe { &*Retained::as_ptr(&surface).cast() };
        unsafe { raw.set_value(kIOSurfaceColorSpace, kCGColorSpaceSRGB) };

        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                size.0,
                size.1,
                false,
            )
        };
        descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
        descriptor.setStorageMode(MTLStorageMode::Shared);
        let texture = device.newTextureWithDescriptor_iosurface_plane(&descriptor, raw, 0)?;
        Some(Buffer {
            surface,
            texture,
            size,
        })
    }
}

pub struct Buffers {
    layer: Retained<CALayer>,
    pool: Vec<Rc<Buffer>>,
    /// The one on screen.
    front: Option<Rc<Buffer>>,
}

impl Buffers {
    pub fn new(layer: Retained<CALayer>) -> Buffers {
        Buffers {
            layer,
            pool: Vec::new(),
            front: None,
        }
    }

    /// A buffer nobody is reading, or `None` if all of them are busy at the moment.
    pub fn free(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        size: (usize, usize),
    ) -> Option<Rc<Buffer>> {
        self.pool.retain(|b| b.size == size);
        let is_front = |b: &Rc<Buffer>| self.front.as_ref().is_some_and(|f| Rc::ptr_eq(f, b));
        let unused = |b: &&Rc<Buffer>| !is_front(b) && !b.surface.isInUse();
        if let Some(b) = self.pool.iter().find(unused) {
            return Some(b.clone());
        }
        if self.pool.len() == MOST {
            return None;
        }
        let new = Rc::new(Buffer::new(device, size)?);
        self.pool.push(new.clone());
        Some(new)
    }

    /// Puts a finished buffer on screen.
    pub fn show(&mut self, buffer: Rc<Buffer>) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // SAFETY: Layers accept IOSurfaces as their contents.
        unsafe { self.layer.setContents(Some(buffer.surface.as_ref())) };
        CATransaction::commit();
        self.front = Some(buffer);
    }

    /// The buffer on screen.
    pub fn front(&self) -> Option<Rc<Buffer>> {
        self.front.clone()
    }

    /// Keeps only the buffer on screen.
    pub fn trim(&mut self) {
        self.pool.clear();
        self.pool.extend(self.front.clone());
    }

    /// Gives everything back.
    pub fn clear(&mut self) {
        self.pool.clear();
        self.front = None;
        unsafe { self.layer.setContents(None) };
    }
}
