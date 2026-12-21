//! The graphics side of WPE WebKit: a display, a toplevel and a view of our own.
//!
//! WPE draws pages on the graphics card into dmabuf buffers (or, with no card to offer, into memory) and hands each
//! one to the view it belongs to. Ours passes them on to the launcher (see `link`), which puts them on screen. Nothing here talks to a window system.
use bnet_client_webproto::DmabufSupport;
use glib::prelude::*;
use glib::subclass::prelude::*;
use std::cell::OnceCell;
use std::ffi::CString;
use wpe_platform::{BufferFormatUsage, BufferFormats, BufferFormatsBuilder, DRMDevice, Display, DisplayImpl, InputMethodContext, InputMethodContextImpl, PreeditString, Toplevel, ToplevelImpl, View, ViewImpl};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct EmbedView;

    #[glib::object_subclass]
    impl ObjectSubclass for EmbedView {
        const NAME: &'static str = "BnetEmbedView";
        type Type = super::EmbedView;
        type ParentType = View;
    }

    impl ObjectImpl for EmbedView {}

    impl ViewImpl for EmbedView {
        fn render_buffer(&self, buffer: wpe_platform::Buffer, _damage: &[wpe_platform::ffi::WPERectangle]) {
            crate::link::present(self.obj().upcast_ref(), buffer);
        }

        fn set_cursor_from_name(&self, name: &str) {
            crate::link::event("cursor", name);
        }
    }

    #[derive(Default)]
    pub struct EmbedToplevel;

    #[glib::object_subclass]
    impl ObjectSubclass for EmbedToplevel {
        const NAME: &'static str = "BnetEmbedToplevel";
        type Type = super::EmbedToplevel;
        type ParentType = Toplevel;
    }

    impl ObjectImpl for EmbedToplevel {}
    impl ToplevelImpl for EmbedToplevel {}

    // Typing goes in as key events; composing text (input methods) is not carried across.
    #[derive(Default)]
    pub struct EmbedInput;

    #[glib::object_subclass]
    impl ObjectSubclass for EmbedInput {
        const NAME: &'static str = "BnetEmbedInput";
        type Type = super::EmbedInput;
        type ParentType = InputMethodContext;
    }

    impl ObjectImpl for EmbedInput {}

    impl InputMethodContextImpl for EmbedInput {
        fn focus_in(&self) {}
        fn focus_out(&self) {}
        fn set_cursor_area(&self, _x: i32, _y: i32, _w: i32, _h: i32) {}
        fn set_surrounding(&self, _text: &str, _cursor: u32, _selection: u32) {}
        fn preedit_string(&self) -> Option<PreeditString> {
            None
        }
        fn reset(&self) {}
    }

    #[derive(Default)]
    pub struct EmbedDisplay {
        pub node: OnceCell<CString>,
        pub formats: OnceCell<Vec<(u32, u64)>>,
        pub view: OnceCell<View>,
        pub input: OnceCell<InputMethodContext>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EmbedDisplay {
        const NAME: &'static str = "BnetEmbedDisplay";
        type Type = super::EmbedDisplay;
        type ParentType = Display;
    }

    impl ObjectImpl for EmbedDisplay {}

    impl DisplayImpl for EmbedDisplay {
        fn create_view(&self) -> &View {
            self.view.get_or_init(|| {
                let view: View = glib::Object::builder::<super::EmbedView>().property("display", self.obj().upcast_ref::<Display>()).build().upcast();
                // The caller takes over a reference of its own, and the display keeps this one.
                std::mem::forget(view.clone());
                view
            })
        }

        fn create_input_method_context(&self) -> &InputMethodContext {
            self.input.get_or_init(|| glib::Object::new::<super::EmbedInput>().upcast())
        }

        fn preferred_dmabuf_formats(&self) -> Option<BufferFormats> {
            let node = self.node.get()?.to_str().ok()?;
            let device = DRMDevice::new(node, Some(node));
            let builder = BufferFormatsBuilder::new(Some(&device));
            builder.append_group(Some(&device), BufferFormatUsage::Rendering);
            for (fourcc, modifier) in self.formats.get()? {
                builder.append_format(*fourcc, *modifier);
            }
            builder.end()
        }

        fn device_node(&self) -> &std::ffi::CStr {
            // No card in memory mode.
            self.node.get().map_or(c"", |n| n.as_c_str())
        }
    }
}

glib::wrapper! {
    pub struct EmbedView(ObjectSubclass<imp::EmbedView>) @extends View;
}

glib::wrapper! {
    pub struct EmbedToplevel(ObjectSubclass<imp::EmbedToplevel>) @extends Toplevel;
}

glib::wrapper! {
    pub struct EmbedInput(ObjectSubclass<imp::EmbedInput>) @extends InputMethodContext;
}

glib::wrapper! {
    pub struct EmbedDisplay(ObjectSubclass<imp::EmbedDisplay>) @extends Display;
}

impl EmbedDisplay {
    /// A display that draws on `support.node` in the formats the compositor takes; without `support` it offers no
    /// graphics card, and pages are drawn in memory.
    pub fn new(support: Option<&DmabufSupport>) -> Self {
        let display: Self = glib::Object::new();
        let imp = display.imp();
        if let Some(support) = support {
            let _ = imp.node.set(CString::new(support.node.as_str()).expect("a path has no NUL"));
            let _ = imp.formats.set(support.formats.clone());
        }
        display
    }

    pub fn toplevel(&self) -> Toplevel {
        glib::Object::builder::<EmbedToplevel>().property("display", self.upcast_ref::<Display>()).property("max-views", 1u32).build().upcast()
    }
}
