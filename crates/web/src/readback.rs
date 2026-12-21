//! Reads a page's picture back from the graphics card, for a launcher that cannot show dmabufs (an X11 session).
//!
//! WPE draws into dmabufs. The picture is imported as an EGL image on the same card and read into memory with the
//! graphics library, which works on every driver (mapping the buffer does not: NVIDIA's cannot). The EGL and GL
//! libraries are loaded when first needed, so a helper that never needs this does not depend on them.
use libloading::Library;
use std::ffi::{CStr, c_char, c_void};

type Egl = *mut c_void;

const EGL_PLATFORM_DEVICE_EXT: u32 = 0x313F;
const EGL_DRM_RENDER_NODE_FILE_EXT: i32 = 0x3377;
const EGL_OPENGL_ES_API: u32 = 0x30A0;
const EGL_CONTEXT_CLIENT_VERSION: i32 = 0x3098;
const EGL_NONE: i32 = 0x3038;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
const PLANE_FD: [i32; 4] = [0x3272, 0x3275, 0x3278, 0x3440];
const PLANE_OFFSET: [i32; 4] = [0x3273, 0x3276, 0x3279, 0x3441];
const PLANE_PITCH: [i32; 4] = [0x3274, 0x3277, 0x327A, 0x3442];
const PLANE_MOD_LO: [i32; 4] = [0x3443, 0x3445, 0x3447, 0x3449];
const PLANE_MOD_HI: [i32; 4] = [0x3444, 0x3446, 0x3448, 0x344A];
const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;

/// One plane of a dmabuf.
pub struct Plane {
    pub fd: i32,
    pub offset: u32,
    pub stride: u32,
}

struct Fns {
    get_platform_display: unsafe extern "C" fn(u32, *mut c_void, *const isize) -> Egl,
    query_devices: unsafe extern "C" fn(i32, *mut *mut c_void, *mut i32) -> u32,
    query_device_string: unsafe extern "C" fn(*mut c_void, i32) -> *const c_char,
    initialize: unsafe extern "C" fn(Egl, *mut i32, *mut i32) -> u32,
    bind_api: unsafe extern "C" fn(u32) -> u32,
    choose_config: unsafe extern "C" fn(Egl, *const i32, *mut *mut c_void, i32, *mut i32) -> u32,
    create_context: unsafe extern "C" fn(Egl, *mut c_void, *mut c_void, *const i32) -> *mut c_void,
    make_current: unsafe extern "C" fn(Egl, *mut c_void, *mut c_void, *mut c_void) -> u32,
    create_image: unsafe extern "C" fn(Egl, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void,
    get_error: unsafe extern "C" fn() -> i32,
    destroy_image: unsafe extern "C" fn(Egl, *mut c_void) -> u32,
    image_target_texture: unsafe extern "C" fn(u32, *mut c_void),
    gen_textures: unsafe extern "C" fn(i32, *mut u32),
    delete_textures: unsafe extern "C" fn(i32, *const u32),
    bind_texture: unsafe extern "C" fn(u32, u32),
    gen_framebuffers: unsafe extern "C" fn(i32, *mut u32),
    bind_framebuffer: unsafe extern "C" fn(u32, u32),
    framebuffer_texture: unsafe extern "C" fn(u32, u32, u32, u32, i32),
    check_framebuffer: unsafe extern "C" fn(u32) -> u32,
    read_pixels: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
}

pub struct Reader {
    f: Fns,
    dpy: Egl,
    fbo: u32,
    _egl: Library,
    _gl: Library,
}

/// A function of the graphics libraries, by name.
///
/// # Safety
/// `T` must be the function's real type.
unsafe fn sym<T: Copy>(lib: &Library, get: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>, name: &str) -> Result<T, String> {
    let c = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
    // SAFETY: a function pointer is the size of a pointer.
    unsafe {
        if let Some(get) = get {
            let p = get(c.as_ptr());
            if !p.is_null() {
                return Ok(std::mem::transmute_copy::<*mut c_void, T>(&p));
            }
        }
        lib.get::<T>(name.as_bytes()).map(|s| *s).map_err(|_| format!("the graphics library has no {name}"))
    }
}

impl Reader {
    /// Opens the card whose render node is `node` for reading pictures back.
    pub fn new(node: &str) -> Result<Self, String> {
        // SAFETY: loading the system's graphics libraries; each function is used with the signature the standard gives it.
        unsafe {
            let egl = Library::new("libEGL.so.1").map_err(|e| format!("no libEGL: {e}"))?;
            let gl = Library::new("libGLESv2.so.2").map_err(|e| format!("no libGLESv2: {e}"))?;
            let get: unsafe extern "C" fn(*const c_char) -> *mut c_void = *egl.get(b"eglGetProcAddress").map_err(|e| format!("no eglGetProcAddress: {e}"))?;
            let get = Some(get);
            let f = Fns {
                get_platform_display: sym(&egl, get, "eglGetPlatformDisplayEXT")?,
                query_devices: sym(&egl, get, "eglQueryDevicesEXT")?,
                query_device_string: sym(&egl, get, "eglQueryDeviceStringEXT")?,
                initialize: sym(&egl, None, "eglInitialize")?,
                bind_api: sym(&egl, None, "eglBindAPI")?,
                choose_config: sym(&egl, None, "eglChooseConfig")?,
                create_context: sym(&egl, None, "eglCreateContext")?,
                make_current: sym(&egl, None, "eglMakeCurrent")?,
                create_image: sym(&egl, get, "eglCreateImageKHR")?,
                get_error: sym(&egl, None, "eglGetError")?,
                destroy_image: sym(&egl, get, "eglDestroyImageKHR")?,
                image_target_texture: sym(&egl, get, "glEGLImageTargetTexture2DOES")?,
                gen_textures: sym(&gl, None, "glGenTextures")?,
                delete_textures: sym(&gl, None, "glDeleteTextures")?,
                bind_texture: sym(&gl, None, "glBindTexture")?,
                gen_framebuffers: sym(&gl, None, "glGenFramebuffers")?,
                bind_framebuffer: sym(&gl, None, "glBindFramebuffer")?,
                framebuffer_texture: sym(&gl, None, "glFramebufferTexture2D")?,
                check_framebuffer: sym(&gl, None, "glCheckFramebufferStatus")?,
                read_pixels: sym(&gl, None, "glReadPixels")?,
            };
            // The device that has this render node.
            let mut devs = [std::ptr::null_mut::<c_void>(); 16];
            let mut n = 0;
            if (f.query_devices)(16, devs.as_mut_ptr(), &mut n) == 0 || n <= 0 {
                return Err("EGL lists no devices".into());
            }
            let dev = devs[..n as usize]
                .iter()
                .copied()
                .find(|d| {
                    let s = (f.query_device_string)(*d, EGL_DRM_RENDER_NODE_FILE_EXT);
                    !s.is_null() && CStr::from_ptr(s).to_str().is_ok_and(|s| s == node)
                })
                .ok_or_else(|| format!("EGL has no device for {node}"))?;
            let dpy = (f.get_platform_display)(EGL_PLATFORM_DEVICE_EXT, dev, std::ptr::null());
            if dpy.is_null() {
                return Err("no EGL display for the device".into());
            }
            let (mut major, mut minor) = (0, 0);
            if (f.initialize)(dpy, &mut major, &mut minor) == 0 {
                return Err("EGL would not start".into());
            }
            if (f.bind_api)(EGL_OPENGL_ES_API) == 0 {
                return Err("no OpenGL ES".into());
            }
            // OpenGL ES 2, and no kind of surface asked for: a device's configurations may offer none (the default is a window).
            let cfg_attribs = [0x3040, 0x4, 0x3033, 0, EGL_NONE];
            let mut cfg = std::ptr::null_mut::<c_void>();
            let mut count = 0;
            if (f.choose_config)(dpy, cfg_attribs.as_ptr(), &mut cfg, 1, &mut count) == 0 || count == 0 {
                return Err("no EGL configuration".into());
            }
            let ctx_attribs = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
            let ctx = (f.create_context)(dpy, cfg, std::ptr::null_mut(), ctx_attribs.as_ptr());
            if ctx.is_null() {
                return Err("no EGL context".into());
            }
            // No surface: the pictures are read from a framebuffer of ours.
            if (f.make_current)(dpy, std::ptr::null_mut(), std::ptr::null_mut(), ctx) == 0 {
                return Err("could not use the EGL context".into());
            }
            let mut fbo = 0;
            (f.gen_framebuffers)(1, &mut fbo);
            Ok(Self { f, dpy, fbo, _egl: egl, _gl: gl })
        }
    }

    /// The picture of a dmabuf as RGBA bytes, rows packed.
    pub fn read(&mut self, width: u32, height: u32, fourcc: u32, modifier: u64, planes: &[Plane]) -> Result<Vec<u8>, String> {
        let mut attribs: Vec<i32> = vec![EGL_WIDTH, width as i32, EGL_HEIGHT, height as i32, EGL_LINUX_DRM_FOURCC_EXT, fourcc as i32];
        for (i, p) in planes.iter().take(4).enumerate() {
            attribs.extend([PLANE_FD[i], p.fd, PLANE_OFFSET[i], p.offset as i32, PLANE_PITCH[i], p.stride as i32]);
            // "Invalid" means the driver knows the layout itself.
            if modifier != 0x00ff_ffff_ffff_ffff {
                attribs.extend([PLANE_MOD_LO[i], (modifier & 0xffff_ffff) as u32 as i32, PLANE_MOD_HI[i], (modifier >> 32) as u32 as i32]);
            }
        }
        attribs.push(EGL_NONE);
        // SAFETY: the calls follow the EGL and GL standards; the image and texture are deleted before returning.
        unsafe {
            let image = (self.f.create_image)(self.dpy, std::ptr::null_mut(), EGL_LINUX_DMA_BUF_EXT, std::ptr::null_mut(), attribs.as_ptr());
            if image.is_null() {
                return Err(format!("EGL would not import the picture (error {:#x}, {fourcc:#x}, modifier {modifier:#x})", (self.f.get_error)()));
            }
            let mut tex = 0;
            (self.f.gen_textures)(1, &mut tex);
            (self.f.bind_texture)(GL_TEXTURE_2D, tex);
            (self.f.image_target_texture)(GL_TEXTURE_2D, image);
            (self.f.bind_framebuffer)(GL_FRAMEBUFFER, self.fbo);
            (self.f.framebuffer_texture)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
            let result = if (self.f.check_framebuffer)(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE {
                let mut out = vec![0u8; width as usize * height as usize * 4];
                (self.f.read_pixels)(0, 0, width as i32, height as i32, GL_RGBA, GL_UNSIGNED_BYTE, out.as_mut_ptr().cast());
                Ok(out)
            } else {
                Err("the picture cannot be read back".to_string())
            };
            (self.f.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (self.f.delete_textures)(1, &tex);
            (self.f.destroy_image)(self.dpy, image);
            result
        }
    }
}
