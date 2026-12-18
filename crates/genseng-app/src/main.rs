mod agent;
mod app;
mod assets;
mod dialogs;
mod macos;
mod selftest;

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let mut profile_override: Option<PathBuf> = None;
    let mut test_profile: Option<PathBuf> = None;
    let mut session_check: Option<String> = None;
    let mut self_test = false;
    let mut report_path: Option<PathBuf> = None;

    for arg in &args {
        if let Some(v) = arg.strip_prefix("--genseng-profile=") {
            profile_override = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--genseng-test-profile=") {
            test_profile = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--genseng-session-check=") {
            session_check = Some(v.to_string());
        } else if arg == "--genseng-self-test" {
            self_test = true;
        } else if let Some(v) = arg.strip_prefix("--genseng-report=") {
            report_path = Some(PathBuf::from(v));
        }
    }

    let exit_code = if let Some(mode) = session_check {
        let profile = test_profile
            .or(profile_override)
            .unwrap_or_else(|| macos::user_data_dir(None));
        selftest::run_session_check(&mode, &profile)
    } else if self_test {
        let profile = profile_override.unwrap_or_else(|| macos::user_data_dir(None));
        selftest::run_self_test(&profile, report_path.as_deref())
    } else {
        app::run_gui(args, profile_override)
    };

    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}
