fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--version") {
        println!("rampe {}", env!("CARGO_PKG_VERSION"));
        return std::process::ExitCode::SUCCESS;
    }
    #[cfg(feature = "ui")]
    return rampe_ui::app::run(args);
    #[cfg(not(feature = "ui"))]
    {
        eprintln!("rampe: built without the ui feature");
        std::process::ExitCode::FAILURE
    }
}
