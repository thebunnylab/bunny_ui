fn main() -> std::process::ExitCode {
    if std::env::var_os(bunny_cli::cargo::compiler::WRAPPER).is_some() {
        return bunny_cli::cargo::compiler::run();
    }
    bunny_cli::main()
}
