//! Trial window for cmail: the addresses of the configured domain, as `cmail list` reports them.

mod list;
mod startup;

use eframe::egui;
use egui::accesskit::{Live, Role};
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
    /// Reload had the keyboard focus when pressed: give it back once Reload is drawn again.
    refocus: bool,
}

impl App {
    fn new(ctx: &egui::Context, cli: Cli, screenshot: Option<PathBuf>, outcome: Outcome) -> App {
        App { answer: start(ctx, &cli), cli, state: State::Loading, screenshot, outcome, refocus: false }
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
        if egui::CentralPanel::default().show(ui, |ui| view(ui, &self.state, &mut self.refocus)).inner {
            self.state = State::Loading;
            self.answer = start(ui.ctx(), &self.cli);
        }
    }
}

fn summary(listing: &Listing) -> String {
    let noun = if listing.rows.len() == 1 { "address" } else { "addresses" };
    format!("{} {noun}, {} enabled", listing.rows.len(), listing.enabled())
}

/// The window's name. The OS title alone leaves the window unnamed for AT-SPI on Linux.
const TITLE: &str = "cmail";

/// Draw the window; true when the user asked to reload.
///
/// There is no Reload while loading, so egui drops its focus: `refocus` remembers a
/// reload pressed from the keyboard and gives the focus back when Reload returns.
fn view(ui: &mut egui::Ui, state: &State, refocus: &mut bool) -> bool {
    ui.ctx().accesskit_node_builder(egui::accesskit_root_id(), |window| window.set_label(TITLE));
    let (heading, status) = match state {
        State::Loading => (TITLE, "Loading addresses…".to_owned()),
        State::Failed(message) => ("Could not load addresses", message.clone()),
        State::Loaded(listing) => (listing.domain.as_str(), summary(listing)),
    };
    // Every state draws these two first, so they keep their ids, and a screen reader
    // reads out their new text when a load starts, finishes or fails.
    let (heading_id, status) = (ui.heading(heading).id, ui.label(status).id);
    ui.ctx().accesskit_node_builder(heading_id, |node| {
        // A label's text is its value; a heading is named by its label.
        node.set_role(Role::Heading);
        node.clear_value();
        node.set_label(heading);
        node.set_level(1);
        node.set_live(Live::Polite);
    });
    ui.ctx().accesskit_node_builder(status, |node| node.set_live(Live::Polite));
    match state {
        State::Loading => return false,
        State::Failed(_) => {}
        State::Loaded(listing) => {
            ui.separator();
            egui::ScrollArea::both().max_height(ui.available_height() - 40.0).show(ui, |ui| {
                table(ui, listing);
                scroll_with_keys(ui);
            });
        }
    }
    ui.add_space(8.0);
    let reload = ui.button("Reload");
    if std::mem::take(refocus) {
        reload.request_focus();
    }
    let clicked = reload.clicked();
    *refocus = clicked && reload.has_focus();
    clicked
}

/// egui scrolls by wheel and drag only. A page keeps a little of the last one in view;
/// Left and Right move a page sideways, for a window too narrow or zoomed for every column.
fn scroll_with_keys(ui: &egui::Ui) {
    let (clip, all) = (ui.clip_rect(), ui.min_rect().height());
    let (page, side) = (clip.height() * 0.8, clip.width() * 0.8);
    let keys = [
        (egui::Key::PageUp, egui::vec2(0.0, page)),
        (egui::Key::PageDown, egui::vec2(0.0, -page)),
        (egui::Key::Home, egui::vec2(0.0, all)),
        (egui::Key::End, egui::vec2(0.0, -all)),
        (egui::Key::ArrowLeft, egui::vec2(side, 0.0)),
        (egui::Key::ArrowRight, egui::vec2(-side, 0.0)),
    ];
    for (key, delta) in keys {
        if ui.input(|input| input.key_pressed(key)) {
            ui.scroll_with_delta(delta);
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
        // A title row, each address, then the catch-all, configured or not.
        let rows = listing.rows.len() + 2;
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::Table);
            node.set_label("Addresses");
            node.set_row_count(rows);
            node.set_column_count(3);
        });
        let titles = ["Address", "Forwards to", "Status"].map(|title| egui::RichText::new(title).strong().into());
        table_row(ui, 0, Role::ColumnHeader, titles);
        for (index, row) in listing.rows.iter().chain(&listing.catch_all).enumerate() {
            let status = if row.enabled { "enabled" } else { "disabled" };
            let target = wrapped(ui, &row.target, target_width).into();
            table_row(ui, index + 1, Role::Cell, [row.address.as_str().into(), target, status.into()]);
        }
        if listing.catch_all.is_none() {
            table_row(ui, rows - 1, Role::Cell, ["catch-all".into(), "".into(), "not configured".into()]);
        }
    });
}

/// One grid row, also a table row for a screen reader: it can then say which address a
/// status belongs to. egui::Grid itself adds no row or cell to the accessibility tree.
fn table_row(ui: &mut egui::Ui, index: usize, role: Role, cells: [egui::WidgetText; 3]) {
    // Takes no space: the row's node only groups the cells drawn into the grid below.
    let row = ui.new_child(egui::UiBuilder::new().accessibility_role(Role::Row)).unique_id();
    let mut bounds = egui::Rect::NOTHING;
    for (column, text) in cells.into_iter().enumerate() {
        let cell = egui::UiBuilder::new().accessibility_role(role).accessibility_parent(row);
        let cell = ui.scope_builder(cell, |ui| ui.label(text)).response;
        ui.ctx().accesskit_node_builder(cell.id, |node| {
            node.set_row_index(index);
            node.set_column_index(column);
        });
        bounds = bounds.union(cell.rect);
    }
    ui.ctx().accesskit_node_builder(row, |node| {
        node.set_row_index(index);
        node.set_bounds(egui::accesskit::Rect::new(
            bounds.min.x.into(),
            bounds.min.y.into(),
            bounds.max.x.into(),
            bounds.max.y.into(),
        ));
    });
    ui.end_row();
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
    use egui_kittest::{
        kittest::{NodeT, Queryable},
        Harness,
    };

    fn args(list: &[&str]) -> Result<Args, String> {
        parse_args(list.iter().map(|arg| arg.to_string()))
    }

    /// The window's widgets are found by the names a screen reader gets from AccessKit.
    fn window(state: State) -> Harness<'static> {
        let mut harness = Harness::new_ui(move |ui| {
            view(ui, &state, &mut false);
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
            |ui, clicks: &mut u32| *clicks += view(ui, &State::Failed("offline".into()), &mut false) as u32,
            0,
        );
        window.get_by_label("Reload").click();
        window.run();
        assert_eq!(*window.state(), 1);
    }

    /// The window as the app drives it: Reload starts loading, a test ends it.
    fn app(state: State) -> Harness<'static, (State, bool)> {
        let mut harness = Harness::new_ui_state(
            |ui, (state, refocus): &mut (State, bool)| {
                if view(ui, state, refocus) {
                    *state = State::Loading;
                }
            },
            (state, false),
        );
        harness.run();
        harness
    }

    fn sample() -> Listing {
        list::parse(list::tests::SAMPLE.as_bytes()).unwrap()
    }

    #[test]
    fn reload_keeps_the_keyboard_focus_through_the_load() {
        for end in [State::Loaded(sample()), State::Failed("offline".into())] {
            let mut window = app(State::Loaded(sample()));
            window.get_by_label("Reload").focus();
            window.run();
            assert!(window.get_by_label("Reload").is_focused());
            window.key_press(egui::Key::Enter);
            window.run();
            assert!(matches!(window.state().0, State::Loading), "Enter must reload");
            assert_eq!(window.query_all_by_label("Reload").count(), 0, "no Reload while loading");
            window.state_mut().0 = end;
            window.run();
            assert!(window.get_by_label("Reload").is_focused(), "Reload must get the focus back");
        }
    }

    #[test]
    fn a_reload_by_mouse_does_not_take_the_focus() {
        let mut window = app(State::Failed("offline".into()));
        window.get_by_label("Reload").click();
        window.run();
        window.state_mut().0 = State::Failed("offline".into());
        window.run();
        assert!(!window.get_by_label("Reload").is_focused());
    }

    #[test]
    fn every_column_can_be_scrolled_into_a_narrow_window_from_the_keyboard() {
        // With Reload focused too, as after a reload: arrow keys must still scroll and leave the focus.
        for focused in [false, true] {
            let mut window = window(State::Loaded(sample()));
            window.set_size(egui::vec2(360.0, 210.0)).run();
            if focused {
                window.get_by_label("Reload").focus();
                window.run();
            }
            let right = |window: &Harness, text| {
                window.query_all_by_label(text).map(|cell| cell.rect().right()).fold(0.0, f32::max)
            };
            let left = |window: &Harness, text| window.get_by_label(text).rect().left();
            let start = left(&window, "Address");
            assert!(right(&window, "Status") > 352.0, "the window must be too narrow for every column");
            window.key_press(egui::Key::ArrowRight);
            window.run();
            for text in ["Status", "enabled", "disabled"] {
                assert!(right(&window, text) <= 352.0, "Right must bring {text} into view");
            }
            assert!(left(&window, "Address") < start, "Right must scroll sideways");
            window.key_press(egui::Key::ArrowLeft);
            window.run();
            assert_eq!(left(&window, "Address"), start, "Left must scroll back to the first column");
            assert_eq!(window.get_by_label("Reload").is_focused(), focused);
        }
    }

    #[test]
    fn a_screen_reader_is_told_when_a_load_finishes_or_fails() {
        let mut window = app(State::Loading);
        let live = |window: &Harness<'_, (State, bool)>, text: &str| {
            let node = window.get_by_label(text).accesskit_node();
            assert_eq!(node.live(), Live::Polite, "{text} must be live");
            node.id()
        };
        let (heading, status) = (live(&window, "cmail"), live(&window, "Loading addresses…"));
        window.state_mut().0 = State::Loaded(sample());
        window.run();
        assert_eq!((live(&window, "example.com"), live(&window, "4 addresses, 3 enabled")), (heading, status));
        window.state_mut().0 = State::Failed("cmail: a domain is required".into());
        window.run();
        let failed = (live(&window, "Could not load addresses"), live(&window, "cmail: a domain is required"));
        assert_eq!(failed, (heading, status), "the same nodes must change, so the change is read out");
    }

    #[test]
    fn the_domain_is_a_heading_the_addresses_a_table_and_the_window_is_named() {
        let window = window(State::Loaded(sample()));
        assert_eq!(window.root().accesskit_node().label().as_deref(), Some("cmail"));
        let domain = window.get_by_label("example.com").accesskit_node();
        assert_eq!((domain.role(), domain.level()), (Role::Heading, Some(1)));
        let table = window.get_by_label("Addresses").accesskit_node();
        assert_eq!(
            (table.role(), table.data().row_count(), table.data().column_count()),
            (Role::Table, Some(6), Some(3))
        );
        // Each text sits in a cell of its row, so a status is read with its address.
        let place = |text: &str| {
            let cell = window.get_by_label(text).accesskit_node().parent().unwrap();
            let row = cell.parent().unwrap();
            assert_eq!(row.role(), Role::Row, "{text}");
            assert_eq!(row.parent().map(|table| table.id()), Some(table.id()), "{text}");
            (cell.role(), row.data().row_index(), cell.data().column_index())
        };
        assert_eq!(place("Status"), (Role::ColumnHeader, Some(0), Some(2)));
        assert_eq!(place("bot@example.com"), (Role::Cell, Some(1), Some(0)));
        let row = |text| place(text).1;
        assert_eq!(row("hello@example.com"), row("owner@example.net (verified)"));
        assert_eq!(place("catch-all"), (Role::Cell, Some(5), Some(0)));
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
