//! Trial window for cmail: the addresses of the configured domain, as `cmail list` reports them.

mod list;
mod startup;

use eframe::egui;
use list::{Cli, Listing};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

const USAGE: &str = "Usage: cmail-app [--cmail PATH] [--config FILE] [--screenshot FILE]

Shows the addresses of the domain in your cmail config.

  --cmail PATH       cmail program to run (default: next to this app, then PATH)
  --config FILE      cmail config to use (default: cmail's own)
  --screenshot FILE  for checks: save this window as a PNG once loaded, then exit;
                     needs --cmail, --config and CMAIL_CF_API=http://127.0.0.1:PORT,
                     so a check never reaches your real config or Cloudflare";

#[derive(Debug, Default, PartialEq)]
struct Args {
    cmail: Option<PathBuf>,
    config: Option<PathBuf>,
    screenshot: Option<PathBuf>,
    help: bool,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let slot = match arg.as_str() {
            "--cmail" => &mut parsed.cmail,
            "--config" => &mut parsed.config,
            "--screenshot" => &mut parsed.screenshot,
            "-h" | "--help" => {
                parsed.help = true;
                continue;
            }
            _ => return Err(format!("unknown argument {arg}")),
        };
        *slot = Some(args.next().filter(|value| !value.is_empty()).ok_or(format!("{arg} needs a value"))?.into());
    }
    if parsed.screenshot.is_some() && (parsed.cmail.is_none() || parsed.config.is_none()) {
        return Err("--screenshot needs --cmail and --config".into());
    }
    Ok(parsed)
}

/// The API a check may use: this machine only, never the CLI's live default.
fn loopback(api: Option<String>) -> Result<String, String> {
    api.filter(|url| {
        let rest = url.strip_prefix("http://127.0.0.1:").unwrap_or_default();
        rest.split('/').next().is_some_and(|port| port.parse::<u16>().is_ok())
    })
    .ok_or("--screenshot needs CMAIL_CF_API=http://127.0.0.1:PORT".into())
}

/// The cmail next to this program, else the one on PATH.
fn default_cmail() -> PathBuf {
    let beside = std::env::current_exe().ok().map(|exe| exe.with_file_name("cmail"));
    beside.filter(|path| path.is_file()).unwrap_or_else(|| "cmail".into())
}

/// What the window shows.
enum State {
    Loading,
    Loaded(Listing),
    Failed(String),
}

/// How a --screenshot run ended; None until it has.
type Outcome = Arc<Mutex<Option<Result<String, String>>>>;

struct App {
    cli: Cli,
    state: State,
    answer: Receiver<Result<Listing, String>>,
    /// Taken when the screenshot is requested.
    screenshot: Option<PathBuf>,
    outcome: Outcome,
}

impl App {
    fn new(ctx: &egui::Context, cli: Cli, screenshot: Option<PathBuf>, outcome: Outcome) -> App {
        App { answer: start(ctx, &cli), cli, state: State::Loading, screenshot, outcome }
    }
}

/// Load in the background, so the window stays responsive while Cloudflare answers.
fn start(ctx: &egui::Context, cli: &Cli) -> Receiver<Result<Listing, String>> {
    let (send, answer) = channel();
    let (ctx, cli) = (ctx.clone(), cli.clone());
    std::thread::spawn(move || {
        let _ = send.send(list::load(&cli));
        ctx.request_repaint();
    });
    answer
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let Ok(answer) = self.answer.try_recv() else { return };
        let summary = answer.as_ref().map(summary).map_err(String::clone);
        self.state = answer.map_or_else(State::Failed, State::Loaded);
        let Some(path) = self.screenshot.take() else { return };
        let (outcome, window) = (self.outcome.clone(), ctx.clone());
        ctx.request_screenshot(move |image| {
            let saved = save_png(&path, &image).map_err(|error| format!("could not save {}: {error}", path.display()));
            *outcome.lock().unwrap() = Some(saved.and(summary));
            window.send_viewport_cmd(egui::ViewportCommand::Close);
            window.request_repaint();
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if egui::CentralPanel::default().show(ui, |ui| view(ui, &self.state)).inner {
            self.state = State::Loading;
            self.answer = start(ui.ctx(), &self.cli);
        }
    }
}

fn summary(listing: &Listing) -> String {
    let noun = if listing.rows.len() == 1 { "address" } else { "addresses" };
    format!("{} {noun}, {} enabled", listing.rows.len(), listing.enabled())
}

/// Draw the window; true when the user asked to reload.
fn view(ui: &mut egui::Ui, state: &State) -> bool {
    match state {
        State::Loading => {
            ui.heading("cmail");
            ui.label("Loading addresses…");
            return false;
        }
        State::Failed(message) => {
            ui.heading("Could not load addresses");
            ui.label(message);
        }
        State::Loaded(listing) => {
            ui.heading(&listing.domain);
            ui.label(summary(listing));
            ui.separator();
            egui::ScrollArea::both().max_height(ui.available_height() - 40.0).show(ui, |ui| {
                table(ui, listing);
                scroll_with_keys(ui);
            });
        }
    }
    ui.add_space(8.0);
    ui.button("Reload").clicked()
}

/// egui scrolls by wheel and drag only. A page keeps a little of the last one in view.
fn scroll_with_keys(ui: &egui::Ui) {
    let (page, all) = (ui.clip_rect().height() * 0.8, ui.min_rect().height());
    let keys =
        [(egui::Key::PageUp, page), (egui::Key::PageDown, -page), (egui::Key::Home, all), (egui::Key::End, -all)];
    for (key, down) in keys {
        if ui.input(|input| input.key_pressed(key)) {
            ui.scroll_with_delta(egui::vec2(0.0, down));
        }
    }
}

fn table(ui: &mut egui::Ui, listing: &Listing) {
    // Grid cells do not wrap; destinations get the width the other columns leave, so Status stays in view.
    let wrapped = |ui: &egui::Ui, text: &str, width: f32| {
        egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
    };
    let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
    let addresses = listing.rows.iter().map(|row| width(&row.address)).fold(width("catch-all"), f32::max);
    let target_width = (ui.available_width() - addresses - width("not configured") - 2.0 * 24.0).max(120.0);
    egui::Grid::new("addresses").num_columns(3).striped(true).spacing([24.0, 8.0]).show(ui, |ui| {
        for title in ["Address", "Forwards to", "Status"] {
            ui.strong(title);
        }
        ui.end_row();
        for row in listing.rows.iter().chain(&listing.catch_all) {
            ui.label(&row.address);
            ui.label(wrapped(ui, &row.target, target_width));
            ui.label(if row.enabled { "enabled" } else { "disabled" });
            ui.end_row();
        }
        if listing.catch_all.is_none() {
            ui.label("catch-all");
            ui.label("");
            ui.label("not configured");
            ui.end_row();
        }
    });
}

fn save_png(path: &std::path::Path, image: &egui::ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    let [width, height] = image.resolution();
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, width.try_into()?, height.try_into()?);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let pixels: Vec<u8> = image.pixels().iter().flat_map(|pixel| pixel.to_srgba_unmultiplied()).collect();
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    Ok(writer.finish()?)
}

fn main() {
    let usage_error = |error: String| -> ! {
        eprintln!("cmail-app: {error}\n\n{USAGE}");
        std::process::exit(2);
    };
    let args = parse_args(std::env::args().skip(1)).unwrap_or_else(|error| usage_error(error));
    if args.help {
        println!("{USAGE}");
        return;
    }
    let checking = args.screenshot.is_some();
    let check_api =
        checking.then(|| loopback(std::env::var("CMAIL_CF_API").ok()).unwrap_or_else(|error| usage_error(error)));
    let cli = Cli { program: args.cmail.unwrap_or_else(default_cmail), config: args.config, check_api };
    let outcome = Outcome::default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("cmail").with_inner_size([720.0, 420.0]),
        ..Default::default()
    };
    let for_app = outcome.clone();
    let app = move |cc: &eframe::CreationContext<'_>| App::new(&cc.egui_ctx, cli, args.screenshot, for_app);
    let ran = startup::catch_startup(|started| {
        let app = move |cc: &eframe::CreationContext<'_>| {
            started();
            Ok(Box::new(app(cc)) as Box<dyn eframe::App>)
        };
        eframe::run_native("cmail", options, Box::new(app))
    });
    let result = match ran {
        Err(error) => Err(error),
        Ok(Err(error)) => Err(format!("could not open the window: {error}")),
        Ok(Ok(())) if !checking => return,
        Ok(Ok(())) => outcome.lock().unwrap().take().unwrap_or(Err("closed before the screenshot".into())),
    };
    match result {
        Ok(summary) => println!("{summary}"),
        Err(error) => {
            eprintln!("cmail-app: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{kittest::Queryable, Harness};

    fn args(list: &[&str]) -> Result<Args, String> {
        parse_args(list.iter().map(|arg| arg.to_string()))
    }

    /// The window's widgets are found by the names a screen reader gets from AccessKit.
    fn window(state: State) -> Harness<'static> {
        let mut harness = Harness::new_ui(move |ui| {
            view(ui, &state);
        });
        harness.run();
        harness
    }

    #[test]
    fn the_window_shows_every_address_of_the_domain() {
        let window = window(State::Loaded(list::parse(list::tests::SAMPLE.as_bytes()).unwrap()));
        for text in [
            "example.com",
            "4 addresses, 3 enabled",
            "bot@example.com",
            "worker parser",
            "contact@example.com",
            "pending@example.org (unverified), ghost@example.io (unregistered)",
            "hello@example.com",
            "owner@example.net (verified)",
            "catch-all",
            "Reload",
        ] {
            window.get_by_label(text);
        }
        assert_eq!(window.query_all_by_label("enabled").count(), 3);
        assert_eq!(window.query_all_by_label("disabled").count(), 2);
    }

    #[test]
    fn a_long_list_scrolls_from_the_keyboard() {
        let mut listing = list::parse(list::tests::SAMPLE.as_bytes()).unwrap();
        let row = |n| list::Row { address: format!("a{n}@example.com"), target: "drop".into(), enabled: true };
        listing.rows = (0..60).map(row).collect();
        let mut window = window(State::Loaded(listing));
        window.set_size(egui::vec2(720.0, 420.0)).run();
        let mut press = |key| {
            window.key_press(key);
            window.run();
            let top = |label| window.get_by_label(label).rect().top();
            (top("a0@example.com"), top("catch-all"), top("Reload"))
        };
        let (start, last, reload) = press(egui::Key::Home);
        assert!(last > reload, "the list must not fit");
        let (paged, ..) = press(egui::Key::PageDown);
        assert!(paged < start - 100.0 && paged > start - reload, "Page Down moved {start} to {paged}");
        assert_eq!(press(egui::Key::PageUp).0, start);
        assert!(press(egui::Key::End).1 < reload, "End must show the last row");
        assert_eq!(press(egui::Key::Home).0, start);
    }

    #[test]
    fn long_destinations_wrap_so_the_status_stays_in_the_window() {
        let mut listing = list::parse(list::tests::SAMPLE.as_bytes()).unwrap();
        let long = "firstname.lastname@example.net (unregistered), other.lastname@example.net (unregistered)";
        listing.rows[0].target = long.into();
        let mut window = window(State::Loaded(listing));
        window.set_size(egui::vec2(720.0, 420.0)).run();
        for (text, count) in [("Status", 1), ("enabled", 3), ("disabled", 2)] {
            let cells: Vec<_> = window.query_all_by_label(text).map(|cell| cell.rect()).collect();
            assert_eq!(cells.len(), count);
            assert!(cells.iter().all(|cell| cell.right() <= 712.0), "{text} is cut off: {cells:?}");
        }
        let height = |text| window.get_by_label(text).rect().height();
        assert!(height(long) > 1.5 * height("owner@example.net (verified)"), "the destinations must wrap");
    }

    #[test]
    fn a_domain_without_a_catch_all_says_it_is_not_configured() {
        let json = list::tests::SAMPLE
            .replace(r#""catch_all":{"enabled":false,"actions":[{"type":"drop","value":[]}]}"#, r#""catch_all":null"#);
        let listing = list::parse(json.as_bytes()).unwrap();
        assert_eq!(listing.catch_all, None);
        let window = window(State::Loaded(listing));
        let row = |text| window.get_by_label(text).rect().center().y;
        assert_eq!(row("catch-all"), row("not configured"), "the two cells must share a row");
        assert_eq!(
            window.query_all_by_label("disabled").count(),
            1,
            "no catch-all status beside the one disabled address"
        );
    }

    #[test]
    fn a_single_address_is_counted_in_the_singular() {
        let mut listing = list::parse(list::tests::SAMPLE.as_bytes()).unwrap();
        listing.rows.truncate(1);
        let window = window(State::Loaded(listing));
        window.get_by_label("1 address, 1 enabled");
        assert_eq!(window.query_all_by_label("1 addresses, 1 enabled").count(), 0);
    }

    #[test]
    fn a_forward_without_a_destination_says_so() {
        let json = list::tests::SAMPLE.replace(r#"{"email":"owner@example.net","state":"verified"}"#, "");
        let window = window(State::Loaded(list::parse(json.as_bytes()).unwrap()));
        let row = |text| window.get_by_label(text).rect().center().y;
        assert_eq!(row("hello@example.com"), row("forward (no destination)"));
    }

    #[test]
    fn a_cli_that_fails_silently_still_explains_itself() {
        let message = list::load(&Cli { program: "false".into(), config: None, check_api: None }).unwrap_err();
        assert_eq!(message, "cmail list failed (exit status: 1)");
        window(State::Failed(message.clone())).get_by_label(&message);
    }

    #[test]
    fn a_rule_name_with_quotes_markup_and_accents_is_shown_unchanged() {
        // Only characters the bundled fonts can draw: the harness fails on a missing glyph.
        let name = r#"Zoë's "sales" <b>&amp;</b> Ünïcødé"#;
        let json = list::tests::SAMPLE.replace("odd rule", &name.replace('"', "\\\""));
        let window = window(State::Loaded(list::parse(json.as_bytes()).unwrap()));
        window.get_by_label(&format!("custom matcher ({name})"));
    }

    #[test]
    fn a_failure_shows_the_message_and_offers_reload() {
        let window = window(State::Failed("cmail: a domain is required".into()));
        window.get_by_label("cmail: a domain is required");
        window.get_by_label("Reload");
    }

    #[test]
    fn reload_is_reported_once_per_click() {
        let mut window = Harness::new_ui_state(
            |ui, clicks: &mut u32| *clicks += view(ui, &State::Failed("offline".into())) as u32,
            0,
        );
        window.get_by_label("Reload").click();
        window.run();
        assert_eq!(*window.state(), 1);
    }

    #[test]
    fn a_check_never_falls_back_to_the_real_cli_or_config() {
        assert!(args(&["--screenshot", "x.png"]).is_err());
        assert!(args(&["--screenshot", "x.png", "--cmail", "c"]).is_err());
        assert!(args(&["--screenshot", "x.png", "--config", "f"]).is_err());
        assert!(args(&["--screenshot", "x.png", "--config", "f", "--cmail", "c"]).is_ok());
        for api in ["", "https://api.cloudflare.com/client/v4", "http://127.0.0.1:9@example.com/", "http://10.0.0.1:9"]
        {
            assert!(loopback(Some(api.into())).is_err(), "{api}");
        }
        assert!(loopback(None).is_err());
        assert!(loopback(Some("http://127.0.0.1:9/client/v4".into())).is_ok());
    }

    #[test]
    fn arguments() {
        assert!(args(&["--config"]).is_err());
        assert!(args(&["--wat"]).is_err());
        assert_eq!(args(&[]), Ok(Args::default()));
    }
}
