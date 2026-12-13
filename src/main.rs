//! Faseela Store entry point.
//!
//! The window, theme, and fonts come from `faseela-ui`; all package work is
//! delegated to the `nawa` client module on background threads (see `app`).

mod app;
mod flatpak;
mod i18n;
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
    // Window title in the requested language; without `--lang` the
    // persisted choice is not known yet here, so keep the bilingual
    // title rather than guessing.
    let title = match args.lang {
        Some(i18n::Lang::English) => "Faseela Store",
        Some(i18n::Lang::Arabic) => "متجر فاسيلا",
        None => "Faseela Store — متجر فاسيلا",
    };
    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            let preset = args.theme.unwrap_or_default();
            theme::apply_preset(&cc.egui_ctx, preset);
            theme::install_fonts(&cc.egui_ctx);
            // Arabic RTL is the default interface direction (English is
            // LTR); the shell re-applies the persisted language and
            // settings every frame after this.
            direction::apply(
                &cc.egui_ctx,
                if args.lang.is_some_and(|lang| !lang.is_rtl()) {
                    direction::Direction::Ltr
                } else {
                    direction::Direction::Rtl
                },
            );
            Ok(Box::new(StoreApp::new(cc, args)))
        }),
    )
}

/// Parse the small flag set used for screenshots and manual testing:
///
/// `--page home|installed|updates`, `--theme light|dark`,
/// `--lang ar|en`, `--package NAME` (open its detail page),
/// `--search TERM`.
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
                        "flathub" => Page::Flathub,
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
            "--flatpak" => args.flatpak_package = value(&mut iter),
            "--size" => {
                if let Some(size) = value(&mut iter)
                    && let Some((width, height)) = size.split_once('x')
                    && let (Ok(width), Ok(height)) = (width.parse::<f32>(), height.parse::<f32>())
                {
                    args.size = Some((width, height));
                }
            }
            "--search" => args.search = value(&mut iter),
            "--lang" => {
                if let Some(lang) = value(&mut iter) {
                    args.lang = i18n::Lang::from_code(&lang);
                }
            }
            "--help" | "-h" => {
                println!(
                    "faseela-store [--page home|apps|installed|updates|flathub] \
                     [--theme light|dark] [--lang ar|en] [--package NAME] \
                     [--search TERM] [--flatpak APPID] [--size WIDTHxHEIGHT]"
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    args
}
