mod app;
mod exec;
mod inhibit;
mod privileged;
mod settings;
mod sleep_hook;
mod startup;
mod sysfs;
mod tray;

use app::AppModel;
use relm4::RelmApp;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--helper") {
        let code = privileged::helper_main();
        std::process::exit(code);
    }
    if args.get(1).map(String::as_str) == Some("--sleep-prepare") {
        let code = privileged::sleep_prepare_main();
        std::process::exit(code);
    }

    let start_hidden = args
        .iter()
        .skip(1)
        .any(|arg| matches!(arg.as_str(), "--hidden" | "--tray" | "--background"));
    let gtk_args: Vec<String> = args
        .into_iter()
        .enumerate()
        .filter(|(index, arg)| {
            *index == 0 || !matches!(arg.as_str(), "--hidden" | "--tray" | "--background")
        })
        .map(|(_, arg)| arg)
        .collect();

    let app = RelmApp::new("com.local.thunderman")
        .visible_on_activate(!start_hidden)
        .with_args(gtk_args);
    app.run::<AppModel>(start_hidden);
}
