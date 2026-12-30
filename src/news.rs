//! The window that tells what is new in the next version.

use std::cell::{Cell, OnceCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::app;
use crate::install::{Failure, Installed};
use crate::links::{self, Target};
use crate::markdown::{Block, Span, blocks};
use crate::ui::{Look, paragraph, rect};
use crate::updates::{LATEST, Update};

const SIZE: NSSize = NSSize::new(520.0, 440.0);
/// Height of the row with the buttons.
const BUTTONS: f64 = 56.0;
/// Where the buttons begin, seen from the right.
const EDGE: f64 = 270.0;

pub struct Ivars {
    window: OnceCell<Retained<NSWindow>>,
    /// Installs the new version, or leads to the download.
    button: OnceCell<Retained<NSButton>>,
    /// What went wrong.
    hint: OnceCell<Retained<NSTextField>>,
    version: String,
    place: Option<Installed>,
    is_loading: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "CrustNews"]
    pub struct NewsWindow;

    unsafe impl NSObjectProtocol for NewsWindow {}

    unsafe impl NSWindowDelegate for NewsWindow {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: &NSNotification) {
            // Whoever closes it does not want it now.
            self.ivars().is_loading.set(false);
            app().window_closes();
        }
    }

    impl NewsWindow {
        #[unsafe(method(install:))]
        fn install(&self, _sender: Option<&AnyObject>) {
            let iv = self.ivars();
            if let Some(place) = &iv.place {
                iv.is_loading.set(true);
                self.offer("Loading…", None);
                app().install_update(place.clone(), iv.version.clone());
            }
        }

        #[unsafe(method(download:))]
        fn download(&self, _sender: Option<&AnyObject>) {
            links::open(&Target::Web(LATEST.into()));
            self.close();
        }

        #[unsafe(method(later:))]
        fn later(&self, _sender: Option<&AnyObject>) {
            self.close();
        }
    }
);

impl NewsWindow {
    pub fn new(mtm: MainThreadMarker, update: &Update) -> Retained<NewsWindow> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            window: OnceCell::new(),
            button: OnceCell::new(),
            hint: OnceCell::new(),
            version: update.version.clone(),
            place: update.place.clone(),
            is_loading: Cell::new(false),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let window = this.build(update);
        window.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        let _ = this.ivars().window.set(window);
        this.offer_to_install();
        this
    }

    /// Whether somebody still waits here for the new version.
    pub fn is_loading(&self) -> bool {
        self.ivars().is_loading.get()
    }

    /// Goes back to the start, because the user does not want to end the programs in the tabs.
    pub fn offer_to_install(&self) {
        self.ivars().is_loading.set(false);
        match self.ivars().place {
            Some(_) => self.offer("Install and Restart", Some(sel!(install:))),
            None => self.offer("Download…", Some(sel!(download:))),
        }
    }

    /// Leaves it to the browser.
    pub fn failed(&self, failure: Failure) {
        self.ivars().is_loading.set(false);
        if let Some(hint) = self.ivars().hint.get() {
            hint.setStringValue(&NSString::from_str(failure.text()));
            // In the middle of the row, with one line as well as with two.
            let width = hint.frame().size.width;
            let height = hint.sizeThatFits(NSSize::new(width, 0.0)).height;
            hint.setFrame(rect(16.0, (BUTTONS - height) / 2.0, width, height));
        }
        self.offer("Download…", Some(sel!(download:)));
    }

    fn offer(&self, title: &str, action: Option<Sel>) {
        if let Some(button) = self.ivars().button.get() {
            button.setTitle(&NSString::from_str(title));
            button.setEnabled(action.is_some());
            // SAFETY: These are methods of this object.
            unsafe { button.setAction(action) };
        }
    }

    pub fn show(&self) {
        if let Some(window) = self.ivars().window.get() {
            window.makeKeyAndOrderFront(None);
        }
    }

    pub fn close(&self) {
        if let Some(window) = self.ivars().window.get() {
            window.close();
        }
    }

    fn build(&self, update: &Update) -> Retained<NSWindow> {
        let mtm = self.mtm();
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, SIZE),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        window.setTitle(ns_string!("What’s New"));
        unsafe { window.setReleasedWhenClosed(false) };
        window.setContentMinSize(NSSize::new(480.0, 240.0));
        window.setCollectionBehavior(NSWindowCollectionBehavior::MoveToActiveSpace);
        window.center();
        let root = window
            .contentView()
            .expect("new windows have a content view");

        let scroll = NSTextView::scrollableTextView(mtm);
        scroll.setFrame(rect(0.0, BUTTONS, SIZE.width, SIZE.height - BUTTONS));
        scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let page = scroll
            .documentView()
            .and_then(|v| v.downcast::<NSTextView>().ok());
        if let Some(page) = page {
            page.setEditable(false);
            page.setTextContainerInset(NSSize::new(16.0, 16.0));
            if let Some(storage) = unsafe { page.textStorage() } {
                storage.setAttributedString(&text(update));
            }
        }
        root.addSubview(&scroll);

        let target: &AnyObject = self;
        let button = |title: &str, action, x: f64, width: f64| {
            let title = NSString::from_str(title);
            let b = unsafe {
                NSButton::buttonWithTitle_target_action(&title, Some(target), Some(action), mtm)
            };
            b.setFrame(rect(x, 14.0, width, 28.0));
            b.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
            root.addSubview(&b);
            b
        };
        let main = button("", sel!(download:), SIZE.width - 176.0, 160.0);
        main.setKeyEquivalent(ns_string!("\r"));
        let _ = self.ivars().button.set(main);
        let later = button("Later", sel!(later:), SIZE.width - EDGE, 90.0);
        later.setKeyEquivalent(ns_string!("\u{1b}"));

        let hint = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
        hint.setFrame(rect(16.0, 8.0, SIZE.width - EDGE - 24.0, 40.0));
        hint.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        hint.setFont(Some(&NSFont::systemFontOfSize(
            NSFont::smallSystemFontSize(),
        )));
        hint.setTextColor(Some(&NSColor::secondaryLabelColor()));
        hint.setSelectable(false);
        root.addSubview(&hint);
        let _ = self.ivars().hint.set(hint);
        window
    }
}

/// The whole page.
fn text(update: &Update) -> Retained<NSAttributedString> {
    let page = NSMutableAttributedString::new();
    let plain = |text: String| {
        vec![Span {
            text,
            ..Span::default()
        }]
    };
    let (version, current) = (&update.version, env!("CARGO_PKG_VERSION"));
    let title = format!("Crust {version} is here");
    add(&page, Block::Heading(1), &plain(title));
    add(&page, Block::Text, &plain(format!("You have {current}.")));
    for (block, spans) in blocks(&update.news) {
        add(&page, block, &spans);
    }
    Retained::into_super(page)
}

fn add(page: &NSMutableAttributedString, block: Block, spans: &[Span]) {
    let (size, strong, above) = match block {
        Block::Heading(1) => (20.0, true, 0.0),
        Block::Heading(2) => (15.0, true, 18.0),
        Block::Heading(_) => (13.0, true, 10.0),
        _ => (13.0, false, 5.0),
    };
    let look = Look {
        size,
        strong,
        above,
        spacing: 2.0,
    };
    let is_item = block == Block::Item;
    let (piece, ranges) = paragraph(is_item, spans, look, &NSColor::labelColor());
    for (span, range) in spans.iter().zip(ranges) {
        let link = span.link.as_deref().map(NSString::from_str);
        if let Some(link) = link.and_then(|l| NSURL::URLWithString(&l)) {
            // SAFETY: The attribute gets a value of the type it is documented with.
            unsafe { piece.addAttribute_value_range(NSLinkAttributeName, &link, range) };
        }
    }
    page.appendAttributedString(&piece);
    let end = NSAttributedString::initWithString(NSAttributedString::alloc(), ns_string!("\n"));
    page.appendAttributedString(&end);
}
