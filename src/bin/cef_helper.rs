fn main() {
    let args = cef::args::Args::new();
    let mut sandbox = cef::sandbox::Sandbox::new();
    sandbox.initialize(args.as_main_args());
    let executable = std::env::current_exe().expect("CEF helper executable path");
    let loader = cef::library_loader::LibraryLoader::new(&executable, true);
    assert!(loader.load(), "could not load Chromium Embedded Framework");
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let exit_code = cef::execute_process(
        Some(args.as_main_args()),
        None::<&mut cef::App>,
        std::ptr::null_mut(),
    );
    std::process::exit(exit_code);
}
