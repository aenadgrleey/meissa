fn main() -> std::process::ExitCode {
    if meissa_openai_auth::serve_local_auth().is_err() {
        eprintln!("Meissa local authentication failed.");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
