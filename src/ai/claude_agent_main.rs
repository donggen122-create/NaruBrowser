// Console subsystem is intentional: Claude supplies actual pipe std handles.
// Register this file as the `naru-browser-mcp` [[bin]] path during integration.
// It must never run the desktop/profile initialization path.
#[cfg(windows)]
fn main() -> std::process::ExitCode {
    naru_browser::ai::run_browser_mcp_helper()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
