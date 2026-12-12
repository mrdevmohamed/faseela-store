//! Faseela Store entry point.
//!
//! The window, theme, and fonts come from `faseela-ui`; all package work is
//! delegated to the `nawa` client module on background threads (see `app`).

mod app;
mod mark;
mod nawa;

use app::{CliArgs, Page, StoreApp};
use faseela_ui::{direction, egui, theme, theme::ThemePreset};

fn main() -> eframe::Result<()> {
    let args = parse_args(std::env::args().skip(1).collect());
    let size = args.size.unwrap_or((1180.0, 760.0));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([size.0, size.1])
            .with_min_inner_size([720.0, 520.0])
            .with_icon(mark::window_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "متجر فاسيلا",
        options,
        Box::new(move |cc| {
            let preset = args.theme.unwrap_or_default();
            theme::apply_preset(&cc.egui_ctx, preset);
            theme::install_fonts(&cc.egui_ctx);
            // Arabic RTL is the primary interface direction; the shell
            // re-applies the persisted settings every frame after this.
            direction::apply(&cc.egui_ctx, direction::Direction::Rtl);
            Ok(Box::new(StoreApp::new(cc, args)))
        }),
    )
}

/// Parse the small flag set used for screenshots and manual testing:
///
/// `--page home|installed|updates`, `--theme light|dark`,
/// `--package NAME` (open its detail page), `--search TERM`.
/// Both `--flag value` and `--flag=value` forms are accepted; unknown
/// flags are ignored so a stray desktop-file argument never blocks launch.
fn parse_args(argv: Vec<String>) -> CliArgs {
    let mut args = CliArgs::default();
    let mut iter = argv.into_iter().peekable();
    while let Some(arg) = iter.next() {
        let (flag, inline_value) = match arg.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (arg, None),
        };
        let value = |iter: &mut std::iter::Peekable<std::vec::IntoIter<String>>| {
            inline_value.clone().or_else(|| iter.next())
        };
        match flag.as_str() {
            "--page" => {
                if let Some(page) = value(&mut iter) {
                    args.page = match page.as_str() {
                        "apps" => Page::Apps,
                        "installed" => Page::Installed,
                        "updates" => Page::Updates,
                        _ => Page::Home,
                    };
                }
            }
            "--theme" => {
                if let Some(theme) = value(&mut iter) {
                    args.theme = Some(match theme.as_str() {
                        "light" => ThemePreset::Light,
                        _ => ThemePreset::FaseelaDark,
                    });
                }
            }
            "--package" => args.package = value(&mut iter),
            "--size" => {
                if let Some(size) = value(&mut iter)
                    && let Some((width, height)) = size.split_once('x')
                    && let (Ok(width), Ok(height)) = (width.parse::<f32>(), height.parse::<f32>())
                {
                    args.size = Some((width, height));
                }
            }
            "--search" => args.search = value(&mut iter),
            "--help" | "-h" => {
                println!(
                    "faseela-store [--page home|apps|installed|updates] \
                     [--theme light|dark] [--package NAME] [--search TERM] \
                     [--size WIDTHxHEIGHT]"
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    args
}
