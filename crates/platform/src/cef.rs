//! CEF windowless browser capture. All CEF and AppKit calls stay on the main thread.

use cef::application_mac::{CefAppProtocol, CrAppControlProtocol, CrAppProtocol};
use cef::*;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, ProtocolBuilder, Sel};
use objc2::{ProtocolType, msg_send, sel};
use objc2_app_kit::NSEvent;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

thread_local! {
    static HANDLING_EVENT: Cell<Bool> = const { Cell::new(Bool::NO) };
    static PREPARED_LOADER: RefCell<Option<library_loader::LibraryLoader>> = const { RefCell::new(None) };
}

extern "C-unwind" fn send_event(this: &AnyObject, _: Sel, event: &NSEvent) {
    HANDLING_EVENT.with(|handling| {
        let previous = handling.replace(Bool::YES);
        let superclass = AnyClass::get(c"GPUIApplication").expect("GPUIApplication is registered");
        let _: () = unsafe { msg_send![super(this, superclass), sendEvent: event] };
        handling.set(previous);
    });
}

extern "C-unwind" fn is_handling_event(_: &AnyObject, _: Sel) -> Bool {
    HANDLING_EVENT.with(Cell::get)
}

extern "C-unwind" fn set_handling_event(_: &AnyObject, _: Sel, value: Bool) {
    HANDLING_EVENT.with(|handling| handling.set(value));
}

wrap_app! {
    struct PadelCefApp {}
    impl App {}
}

wrap_render_handler! {
    struct PadelRenderHandler {
        width: u32,
        height: u32,
        frame: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                rect.width = self.width as i32;
                rect.height = self.height as i32;
            }
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            kind: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: i32,
            height: i32,
        ) {
            if kind != PaintElementType::default()
                || buffer.is_null()
                || width != self.width as i32
                || height != self.height as i32
            {
                return;
            }
            let Some(len) = (self.width as usize)
                .checked_mul(self.height as usize)
                .and_then(|pixels| pixels.checked_mul(4))
            else {
                return;
            };
            // SAFETY: CEF guarantees a BGRA buffer of width*height*4 bytes for
            // the duration of OnPaint. It is copied before the callback returns.
            let pixels = unsafe { std::slice::from_raw_parts(buffer, len) }.to_vec();
            (self.frame)(pixels);
        }
    }
}

wrap_load_handler! {
    struct PadelLoadHandler { css: String }
    impl LoadHandler {
        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _http_status_code: i32,
        ) {
            if self.css.trim().is_empty() {
                return;
            }
            let Ok(css) = serde_json::to_string(&self.css) else {
                log::warn!("No se pudo codificar el CSS de la fuente CEF");
                return;
            };
            let script = format!(
                "(function(){{var s=document.createElement('style');s.textContent={css};\
                 (document.head||document.documentElement).appendChild(s);}})();"
            );
            if let Some(frame) = frame {
                frame.execute_java_script(
                    Some(&script.as_str().into()),
                    Some(&"midulive://browser-style".into()),
                    1,
                );
            }
        }
    }
}

wrap_client! {
    struct PadelCefClient {
        renderer: RenderHandler,
        load_handler: LoadHandler,
    }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.renderer.clone())
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load_handler.clone())
        }
    }
}

struct Runtime {
    browsers: HashMap<u64, Browser>,
    _app: App,
}

thread_local! {
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static PUMP_STARTED: AtomicBool = AtomicBool::new(false);
static PUMP_PENDING: AtomicBool = AtomicBool::new(false);
static PUMP_STOP: AtomicBool = AtomicBool::new(false);
static APPLICATION_PREPARED: OnceLock<()> = OnceLock::new();
static PUMP_THREAD: OnceLock<StdMutex<Option<JoinHandle<()>>>> = OnceLock::new();

/// Installs Chromium's NSApplication subclass before GPUI creates the app.
pub fn prepare_application() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(contents) = exe.parent().and_then(|path| path.parent()) else {
        return;
    };
    if !contents
        .join("Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework")
        .is_file()
    {
        return;
    }
    if let Err(error) = prepare_cef_application(&exe) {
        log::error!("No se pudo preparar CEF: {error}");
        return;
    }
    // CEF's run-loop observers must be installed before NSApplication starts
    // running, otherwise they can see an exit without the matching entry.
    match initialize() {
        Ok(runtime) => {
            RUNTIME.with(|state| *state.borrow_mut() = Some(runtime));
            if let Err(error) = start_message_pump() {
                RUNTIME.with(|state| drop(state.borrow_mut().take()));
                cef::shutdown();
                log::error!("No se pudo iniciar CEF: {error}");
            }
        }
        Err(error) => log::error!("No se pudo iniciar CEF: {error}"),
    }
}

fn prepare_cef_application(exe: &std::path::Path) -> Result<(), String> {
    if APPLICATION_PREPARED.get().is_some() {
        return Ok(());
    }
    let loader = library_loader::LibraryLoader::new(exe, false);
    if !loader.load() {
        return Err("no se pudo cargar Chromium Embedded Framework".into());
    }
    let superclass = AnyClass::get(c"GPUIApplication")
        .ok_or_else(|| "no se encontró la clase de aplicación de GPUI".to_string())?;
    let mut class = ClassBuilder::new(c"PadelCefApplication", superclass)
        .ok_or_else(|| "no se pudo crear la clase de aplicación CEF".to_string())?;
    let cr_app = <dyn CrAppProtocol>::protocol()
        .ok_or_else(|| "no se encontró CrAppProtocol".to_string())?;
    let cr_control = <dyn CrAppControlProtocol>::protocol()
        .ok_or_else(|| "no se encontró CrAppControlProtocol".to_string())?;
    let cef_app = match <dyn CefAppProtocol>::protocol() {
        Some(protocol) => protocol,
        None => {
            let mut protocol = ProtocolBuilder::new(c"CefAppProtocol")
                .ok_or_else(|| "no se pudo crear CefAppProtocol".to_string())?;
            protocol.add_protocol(cr_control);
            protocol.register()
        }
    };
    class.add_protocol(cr_app);
    class.add_protocol(cr_control);
    class.add_protocol(cef_app);
    unsafe {
        class.add_method(
            sel!(sendEvent:),
            send_event as extern "C-unwind" fn(_, _, _),
        );
        class.add_method(
            sel!(isHandlingSendEvent),
            is_handling_event as extern "C-unwind" fn(_, _) -> _,
        );
        class.add_method(
            sel!(setHandlingSendEvent:),
            set_handling_event as extern "C-unwind" fn(_, _, _),
        );
        let class = class.register();
        let _: *mut AnyObject = msg_send![class, sharedApplication];
    }
    PREPARED_LOADER.with(|prepared| *prepared.borrow_mut() = Some(loader));
    let _ = APPLICATION_PREPARED.set(());
    Ok(())
}

/// Starts a browser asynchronously. `frame` receives owned BGRA bytes.
pub fn open(
    url: String,
    width: u32,
    height: u32,
    fps: u32,
    css: String,
    frame: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    dispatch2::DispatchQueue::main().exec_async(move || {
        if let Err(error) = open_on_main(id, &url, width, height, fps, &css, frame) {
            log::error!("No se pudo iniciar la fuente CEF: {error}");
        }
    });
    id
}

pub fn close(id: u64) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        let browser = RUNTIME.with(|runtime| {
            runtime
                .borrow_mut()
                .as_mut()
                .and_then(|r| r.browsers.remove(&id))
        });
        if let Some(browser) = browser {
            if let Some(host) = browser.host() {
                host.close_browser(1);
            }
        }
    });
}

pub fn set_hidden(id: u64, hidden: bool) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        RUNTIME.with(|runtime| {
            if let Some(browser) = runtime.borrow().as_ref().and_then(|r| r.browsers.get(&id)) {
                if let Some(host) = browser.host() {
                    host.was_hidden(i32::from(hidden));
                }
            }
        });
    });
}

pub fn shutdown() {
    PUMP_STOP.store(true, Ordering::Release);
    if let Some(thread) = PUMP_THREAD
        .get()
        .and_then(|thread| thread.lock().ok())
        .and_then(|mut thread| thread.take())
    {
        let _ = thread.join();
    }
    RUNTIME.with(|runtime| {
        if let Some(mut runtime) = runtime.borrow_mut().take() {
            for browser in runtime.browsers.values() {
                if let Some(host) = browser.host() {
                    host.close_browser(1);
                }
            }
            for iteration in 0..400 {
                do_message_loop_work();
                if iteration >= 49 && runtime.browsers.is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            runtime.browsers.clear();
            cef::shutdown();
        }
    });
    PREPARED_LOADER.with(|prepared| drop(prepared.borrow_mut().take()));
}

fn open_on_main(
    id: u64,
    url: &str,
    width: u32,
    height: u32,
    fps: u32,
    css: &str,
    frame: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
) -> Result<(), String> {
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err("tamaño fuera de rango".into());
    }
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let runtime = runtime.as_mut().ok_or_else(|| {
            "CEF no se inicializó. Abre la app generada con scripts/bundle.sh".to_string()
        })?;
        let main_exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let app_contents = main_exe
            .parent()
            .and_then(|path| path.parent())
            .ok_or_else(|| "ruta del bundle inválida".to_string())?;
        let helper = app_contents
            .join("Frameworks/PadelGuaraniLive Helper.app/Contents/MacOS/PadelGuaraniLive Helper");
        if !helper.is_file() {
            return Err(format!(
                "no existe el proceso auxiliar: {}",
                helper.display()
            ));
        }
        let mut client = PadelCefClient::new(
            PadelRenderHandler::new(width, height, frame),
            PadelLoadHandler::new(css.to_owned()),
        );
        let window = WindowInfo {
            windowless_rendering_enabled: 1,
            runtime_style: RuntimeStyle::ALLOY,
            ..Default::default()
        };
        let browser_settings = BrowserSettings {
            windowless_frame_rate: fps.clamp(1, 60) as i32,
            background_color: 0,
            ..Default::default()
        };
        let browser = browser_host_create_browser_sync(
            Some(&window),
            Some(&mut client),
            Some(&url.into()),
            Some(&browser_settings),
            None,
            None,
        )
        .ok_or_else(|| "CEF rechazó la creación del navegador".to_string())?;
        runtime.browsers.insert(id, browser);
        Ok(())
    })
}

fn initialize() -> Result<Runtime, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let cef_framework = exe
        .parent()
        .and_then(|path| path.parent())
        .map(|contents| contents.join("Frameworks/Chromium Embedded Framework.framework"))
        .ok_or_else(|| "ruta del bundle inválida".to_string())?;
    if !cef_framework.is_dir() {
        return Err(
            "CEF no está empaquetado. Vuelve a generar la app con scripts/bundle.sh".into(),
        );
    }
    if APPLICATION_PREPARED.get().is_none() {
        return Err("no se pudo preparar la aplicación para CEF".into());
    }
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let contents = exe
        .parent()
        .and_then(|path| path.parent())
        .ok_or_else(|| "ruta del bundle inválida".to_string())?;
    let frameworks = contents.join("Frameworks");
    let resources = cef_framework.join("Resources");
    let cache = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "no se encontró el directorio HOME".to_string())?
        .join("Library/Application Support/PadelGuarani/CEF");
    std::fs::create_dir_all(&cache).map_err(|error| error.to_string())?;
    let args = args::Args::new();
    let settings = Settings {
        windowless_rendering_enabled: 1,
        external_message_pump: 1,
        browser_subprocess_path: frameworks
            .join("PadelGuaraniLive Helper.app/Contents/MacOS/PadelGuaraniLive Helper")
            .to_string_lossy()
            .as_ref()
            .into(),
        framework_dir_path: cef_framework.to_string_lossy().as_ref().into(),
        main_bundle_path: contents
            .parent()
            .ok_or_else(|| "bundle principal inválido".to_string())?
            .to_string_lossy()
            .as_ref()
            .into(),
        root_cache_path: cache.to_string_lossy().as_ref().into(),
        cache_path: cache.join("Default").to_string_lossy().as_ref().into(),
        resources_dir_path: resources.to_string_lossy().as_ref().into(),
        locales_dir_path: resources.join("locales").to_string_lossy().as_ref().into(),
        ..Default::default()
    };
    let mut app = PadelCefApp::new();
    if cef::initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    ) != 1
    {
        return Err("cef_initialize devolvió un error".into());
    }
    Ok(Runtime {
        browsers: HashMap::new(),
        _app: app,
    })
}

fn start_message_pump() -> Result<(), String> {
    if PUMP_STARTED.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let thread = std::thread::Builder::new()
        .name("padel-cef-pump".into())
        .spawn(|| {
            while !PUMP_STOP.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
                if PUMP_STOP.load(Ordering::Acquire) {
                    break;
                }
                if !PUMP_PENDING.swap(true, Ordering::AcqRel) {
                    dispatch2::DispatchQueue::main().exec_async(|| {
                        RUNTIME.with(|runtime| {
                            if runtime.borrow().is_some() {
                                do_message_loop_work();
                            }
                        });
                        PUMP_PENDING.store(false, Ordering::Release);
                    });
                }
            }
        })
        .map_err(|error| format!("no se pudo iniciar el reloj de mensajes CEF: {error}"))?;
    *PUMP_THREAD
        .get_or_init(|| StdMutex::new(None))
        .lock()
        .map_err(|error| format!("no se pudo guardar el hilo de CEF: {error}"))? = Some(thread);
    Ok(())
}
