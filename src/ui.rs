//! The desktop window: the QR code, requests to answer, files to send, and transfers.

use std::{
    io,
    net::Ipv4Addr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, ColorImage, ComboBox, Context, CornerRadius, Frame,
    Id, Layout, Margin, Modal, ProgressBar, RichText, ScrollArea, TextureHandle, TextureOptions,
    Ui, UserAttentionType, Vec2, ViewportBuilder, ViewportCommand, load::SizedTexture,
};
use parking_lot::Mutex;
use qrcode::{EcLevel, QrCode};

use crate::{
    hub::{Event, Hub, Phase, Recipient, ShareState, ShareView, TransferView},
    net::{self, Address},
    settings::Settings,
};

const ACCENT: Color32 = Color32::from_rgb(0x0b, 0x7a, 0x4b);
const BAD: Color32 = Color32::from_rgb(0xd0, 0x45, 0x3b);
const QR_SIZE: f32 = 236.0;
const QUIET_ZONE: usize = 4;
const LOOK_FOR_NETWORKS_EVERY: Duration = Duration::from_secs(5);
/// Files listed by name in a request before "and 12 more".
const NAMED_FILES: usize = 5;

/// Shows the window until it is closed. `port` is where the link listens, or
/// why it does not.
///
/// # Errors
/// If the window cannot be opened.
pub fn run(hub: Arc<Hub>, port: io::Result<u16>) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("scan2pc")
            .with_inner_size([440.0, 760.0])
            .with_min_inner_size([360.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "scan2pc",
        options,
        Box::new(|creation| {
            let ctx = &creation.egui_ctx;
            for theme in [egui::Theme::Light, egui::Theme::Dark] {
                ctx.style_mut_of(theme, |style| {
                    style.spacing.button_padding = Vec2::new(12.0, 6.0);
                    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
                    style.visuals.weak_text_alpha = 0.85;
                });
            }
            let waker = ctx.clone();
            hub.listen(move |event| {
                if event == Event::Request {
                    waker.send_viewport_cmd(ViewportCommand::Minimized(false));
                    waker.send_viewport_cmd(ViewportCommand::Focus);
                    let blink = UserAttentionType::Critical;
                    waker.send_viewport_cmd(ViewportCommand::RequestUserAttention(blink));
                }
                waker.request_repaint();
            });
            Ok(Box::new(App::new(hub, port)))
        }),
    )
}

struct App {
    hub: Arc<Hub>,
    port: io::Result<u16>,
    addresses: Vec<Address>,
    addresses_read: Instant,
    /// The network picked by hand, if any.
    chosen: Option<Ipv4Addr>,
    /// The QR code on screen, and the link that it holds.
    qr: Option<(String, TextureHandle)>,
    /// Files picked for a phone, on their way out of the file dialog or still
    /// waiting for a choice between phones.
    outbox: Arc<Mutex<Vec<PathBuf>>>,
    /// Why the last files were not sent.
    notice: Option<String>,
}

impl App {
    fn new(hub: Arc<Hub>, port: io::Result<u16>) -> Self {
        Self {
            hub,
            port,
            addresses: net::addresses(),
            addresses_read: Instant::now(),
            chosen: None,
            qr: None,
            outbox: Arc::default(),
            notice: None,
        }
    }

    fn address(&self) -> Option<&Address> {
        let chosen = self.addresses.iter().find(|a| Some(a.ip) == self.chosen);
        chosen.or_else(|| self.addresses.first())
    }

    fn connect_section(&mut self, ui: &mut Ui) {
        let port = match &self.port {
            Ok(port) => *port,
            Err(error) => {
                ui.heading("scan2pc can't receive files");
                ui.label(format!("Windows did not let it use the network: {error}"));
                return;
            }
        };
        let Some(ip) = self.address().map(|address| address.ip) else {
            ui.heading("Connect to Wi-Fi");
            ui.label("Join the same Wi-Fi as your phone, or your phone's hotspot.");
            return;
        };

        ui.label(
            RichText::new("Scan with your iPhone's camera")
                .size(20.0)
                .strong(),
        );
        // The part after # stays in the phone's browser until it pairs.
        let link = format!("http://{ip}:{port}/#pair={}", self.hub.pair_code().as_str());
        if self.qr.as_ref().is_none_or(|(shown, _)| *shown != link) {
            self.qr = qr_image(&link).map(|image| {
                let texture = ui.ctx().load_texture("qr", image, TextureOptions::NEAREST);
                (link, texture)
            });
        }
        if let Some((_, texture)) = &self.qr {
            let image = SizedTexture::new(texture.id(), Vec2::splat(QR_SIZE));
            ui.add(egui::Image::new(image).corner_radius(CornerRadius::same(12)))
                .on_hover_text("Works for one phone, then changes");
        }
        self.network_picker(ui, ip);
        ui.weak("Your phone must be on this network too.");
    }

    fn network_picker(&mut self, ui: &mut Ui, current: Ipv4Addr) {
        let label = |address: &Address| format!("{}  ({})", address.ip, address.interface);
        let [first, _, ..] = self.addresses.as_slice() else {
            if let Some(address) = self.address() {
                ui.label(label(address));
            }
            return;
        };
        let selected = self.address().unwrap_or(first);
        let mut choice = current;
        ComboBox::from_id_salt("network")
            .width(QR_SIZE)
            .selected_text(label(selected))
            .show_ui(ui, |ui| {
                for address in &self.addresses {
                    ui.selectable_value(&mut choice, address.ip, label(address));
                }
            });
        if choice != current {
            self.chosen = Some(choice);
        }
    }

    fn folder_section(&self, ui: &mut Ui) {
        let folder = self.hub.folder();
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Open").clicked() {
                    // It is only created when the first file arrives.
                    let opened = std::fs::create_dir_all(&folder)
                        .and_then(|()| open::that_detached(&folder));
                    if let Err(error) = opened {
                        tracing::warn!(%error, "could not open the folder");
                    }
                }
                if ui.button("Change").clicked() {
                    self.pick_folder(ui.ctx().clone());
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let text = folder.display().to_string();
                    ui.add(egui::Label::new(format!("Saving to {text}")).truncate())
                        .on_hover_text(text);
                });
            });
        });
    }

    /// Uses its own thread, so that running transfers stay on screen.
    fn pick_folder(&self, ctx: Context) {
        let hub = Arc::clone(&self.hub);
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new()
                .set_title("Where should files be saved?")
                .set_directory(hub.folder());
            if let Some(folder) = dialog.pick_folder() {
                hub.set_folder(folder.clone());
                if let Err(error) = (Settings { folder }).save() {
                    tracing::warn!(%error, "could not save the settings");
                }
                ctx.request_repaint();
            }
        });
    }

    fn send_section(&mut self, ui: &mut Ui, recipients: &[Recipient]) {
        let text = match recipients {
            [only] => format!("Send files to {}", only.label),
            _ => "Send files to a phone".to_owned(),
        };
        let size = Vec2::new(ui.available_width(), 34.0);
        let clicked = ui
            .add_enabled_ui(!recipients.is_empty(), |ui| {
                ui.add_sized(size, Button::new(text))
            })
            .inner
            .on_hover_text("You can also drop files on this window")
            .on_disabled_hover_text("Scan the code with your phone first")
            .clicked();
        if clicked {
            self.notice = None;
            self.pick_files(ui.ctx().clone());
        }
        if let Some(notice) = &self.notice {
            ui.label(notice);
        }
    }

    fn pick_files(&self, ctx: Context) {
        let outbox = Arc::clone(&self.outbox);
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().set_title("Which files should go to the phone?");
            if let Some(files) = dialog.pick_files() {
                outbox.lock().extend(files);
                ctx.request_repaint();
            }
        });
    }

    fn take_dropped_files(&mut self, ctx: &Context, recipients: &[Recipient]) {
        let dropped: Vec<_> = ctx.input(|input| {
            let files = input.raw.dropped_files.iter();
            files.map(|file| file.path().to_owned()).collect()
        });
        if dropped.is_empty() {
            return;
        }
        if recipients.is_empty() {
            self.notice = Some("Scan the code with your phone first, then drop again.".to_owned());
        } else {
            self.notice = None;
            self.outbox.lock().extend(dropped);
        }
    }

    /// Sends what was picked, after asking which phone if there are several.
    fn empty_outbox(&mut self, ctx: &Context, recipients: &[Recipient]) {
        let count = self.outbox.lock().len();
        if count == 0 {
            return;
        }
        let chosen = match recipients {
            [] => None,
            [only] => Some(only),
            several => {
                let mut chosen = None;
                let mut cancelled = false;
                Modal::new(Id::unique("recipient"))
                    .frame(dialog_frame(ctx))
                    .show(ctx, |ui| {
                        ui.set_width(280.0);
                        ui.label(RichText::new("Send to which phone?").size(18.0).strong());
                        let size = Vec2::new(ui.available_width(), 36.0);
                        for recipient in several {
                            if ui.add_sized(size, Button::new(&recipient.label)).clicked() {
                                chosen = Some(recipient);
                            }
                        }
                        cancelled = ui.button("Cancel").clicked();
                    });
                if chosen.is_none() && !cancelled {
                    return;
                }
                chosen
            }
        };
        let paths = std::mem::take(&mut *self.outbox.lock());
        if let Some(recipient) = chosen {
            let skipped = self.hub.share(recipient, &paths);
            self.notice = (skipped > 0).then(|| {
                "Folders can't be sent. Zip them first, or pick the files inside.".to_owned()
            });
        }
    }

    fn transfers_section(&self, ui: &mut Ui, transfers: &[TransferView]) {
        let shares = self.hub.shares();
        let finished = transfers.iter().any(|t| t.phase.is_over())
            || shares.iter().any(|s| s.state == ShareState::Sent);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Transfers").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if finished && ui.button("Clear").clicked() {
                    self.hub.clear_finished();
                }
                let phones = self.hub.paired_phones();
                if phones > 0
                    && ui
                        .button("Disconnect phones")
                        .on_hover_text(format!("{phones} paired. They must scan again."))
                        .clicked()
                {
                    self.hub.disconnect_all();
                }
            });
        });
        if transfers.is_empty() && shares.is_empty() {
            ui.weak("Files you send and receive will show up here.");
        }
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Both lists are in order, so merge them, newest first.
                let mut transfers = transfers.iter().rev().peekable();
                let mut shares = shares.iter().rev().peekable();
                loop {
                    match (transfers.peek(), shares.peek()) {
                        (Some(transfer), share) if share.is_none_or(|s| s.id < transfer.id) => {
                            self.transfer_row(ui, transfer);
                            transfers.next();
                        }
                        (_, Some(share)) => {
                            self.share_row(ui, share);
                            shares.next();
                        }
                        _ => break,
                    }
                }
            });
    }

    fn transfer_row(&self, ui: &mut Ui, transfer: &TransferView) {
        Frame::group(ui.style())
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if transfer.phase == Phase::Receiving {
                            if ui.button("Cancel").clicked() {
                                self.hub.cancel(transfer.id);
                            }
                        } else {
                            let (text, color) = outcome(ui, &transfer.phase);
                            ui.colored_label(color, text);
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(title(transfer)).truncate());
                        });
                    });
                });
                if transfer.phase == Phase::Receiving {
                    ui.add(
                        ProgressBar::new(fraction(transfer.received, transfer.total))
                            .desired_height(8.0)
                            .fill(ACCENT),
                    );
                    let (done, total) = (size(transfer.received), size(transfer.total));
                    ui.weak(format!("{done} of {total} from {}", transfer.device));
                } else if let Phase::Failed(reason) = &transfer.phase {
                    ui.weak(format!("Stopped because {reason}."));
                } else {
                    ui.weak(format!("{} from {}", size(transfer.total), transfer.device));
                }
            });
    }

    fn share_row(&self, ui: &mut Ui, share: &ShareView) {
        Frame::group(ui.style())
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        match share.state {
                            ShareState::Waiting => {
                                if ui.button("Take back").clicked() {
                                    self.hub.unshare(share.id);
                                }
                            }
                            ShareState::Sending { .. } => {
                                ui.weak("Sending");
                            }
                            ShareState::Sent => {
                                ui.colored_label(success(ui), "Sent");
                            }
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let name = RichText::new(&share.name).strong();
                            ui.add(egui::Label::new(name).truncate());
                        });
                    });
                });
                let (total, device) = (size(share.size), &share.device);
                match share.state {
                    ShareState::Waiting => {
                        ui.weak(format!("{total}. Tap Save on the {device}."));
                    }
                    ShareState::Sending { sent } => {
                        ui.add(
                            ProgressBar::new(fraction(sent, share.size))
                                .desired_height(8.0)
                                .fill(ACCENT),
                        );
                        ui.weak(format!("{} of {total} to {device}", size(sent)));
                    }
                    ShareState::Sent => {
                        ui.weak(format!("{total} to {device}"));
                    }
                }
            });
    }

    fn request_dialog(&self, ctx: &Context, request: &TransferView) {
        let modal = Modal::new(Id::unique(("request", request.id))).frame(dialog_frame(ctx));
        modal.show(ctx, |ui| {
            ui.set_width(320.0);
            let count = request.files.len();
            let files = if count == 1 { "file" } else { "files" };
            let question = format!("Receive {count} {files} from {}?", request.device);
            ui.label(RichText::new(question).size(18.0).strong());
            for (name, bytes) in request.files.iter().take(NAMED_FILES) {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.weak(size(*bytes));
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(name.as_str()).truncate());
                        });
                    });
                });
            }
            if count > NAMED_FILES {
                ui.weak(format!("and {} more", count - NAMED_FILES));
            }
            ui.weak(format!("{} in total", size(request.total)));
            ui.add_space(8.0);
            ui.columns(2, |columns| {
                let wide = |ui: &Ui| Vec2::new(ui.available_width(), 36.0);
                let size = wide(&columns[0]);
                if columns[0].add_sized(size, Button::new("Reject")).clicked() {
                    self.hub.reject(request.id);
                }
                let accept = Button::new(RichText::new("Accept").color(Color32::WHITE).strong());
                if columns[1].add_sized(size, accept.fill(ACCENT)).clicked() {
                    self.hub.accept(request.id);
                }
            });
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        if self.addresses_read.elapsed() > LOOK_FOR_NETWORKS_EVERY {
            self.addresses = net::addresses();
            self.addresses_read = Instant::now();
        }
        // Also renews the QR code before it expires.
        ui.ctx().request_repaint_after(LOOK_FOR_NETWORKS_EVERY);

        let transfers = self.hub.transfers();
        let recipients = self.hub.recipients();
        self.take_dropped_files(ui.ctx(), &recipients);
        CentralPanel::default()
            .frame(Frame::central_panel(ui.style()).inner_margin(Margin::same(20)))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| self.connect_section(ui));
                ui.add_space(8.0);
                ui.separator();
                self.folder_section(ui);
                self.send_section(ui, &recipients);
                ui.separator();
                self.transfers_section(ui, &transfers);
            });
        if let Some(request) = transfers.iter().find(|t| t.phase == Phase::Pending) {
            self.request_dialog(ui.ctx(), request);
        } else {
            self.empty_outbox(ui.ctx(), &recipients);
        }
    }
}

fn title(transfer: &TransferView) -> RichText {
    let text = match transfer.files.as_slice() {
        [(name, _)] => name.as_str().to_owned(),
        files => format!("{} files", files.len()),
    };
    RichText::new(text).strong()
}

fn dialog_frame(ctx: &Context) -> Frame {
    Frame::popup(&ctx.global_style()).inner_margin(Margin::same(20))
}

fn success(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(0x4f, 0xd1, 0x9a)
    } else {
        ACCENT
    }
}

fn outcome(ui: &Ui, phase: &Phase) -> (&'static str, Color32) {
    let quiet = ui.visuals().weak_text_color();
    match phase {
        Phase::Pending => ("Waiting", quiet),
        Phase::Receiving => ("Receiving", quiet),
        Phase::Completed => ("Saved", success(ui)),
        Phase::Rejected => ("Rejected", quiet),
        Phase::Cancelled => ("Cancelled", quiet),
        Phase::Failed(_) => ("Failed", BAD),
    }
}

#[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn fraction(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        return 1.0;
    }
    (part as f64 / whole as f64) as f32
}

#[expect(clippy::cast_precision_loss)]
fn size(bytes: u64) -> String {
    let mut amount = bytes as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if amount < 1000.0 {
            break;
        }
        amount /= 1000.0;
        unit = next;
    }
    let decimals = usize::from(!matches!(unit, "B" | "KB") && amount < 100.0);
    format!("{amount:.decimals$} {unit}")
}

/// One pixel per module, with the white border that scanners need.
fn qr_image(text: &str) -> Option<ColorImage> {
    let code = QrCode::with_error_correction_level(text, EcLevel::M).ok()?;
    let side = code.width() + 2 * QUIET_ZONE;
    let mut image = ColorImage::filled([side, side], Color32::WHITE);
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = (index % code.width(), index / code.width());
            image[(x + QUIET_ZONE, y + QUIET_ZONE)] = Color32::BLACK;
        }
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_500), "2 KB");
        assert_eq!(size(2_500_000), "2.5 MB");
        assert_eq!(size(4_200_000_000), "4.2 GB");
    }

    #[test]
    fn progress_handles_empty_transfers() {
        assert!((fraction(0, 0) - 1.0).abs() < f32::EPSILON);
        assert!((fraction(1, 4) - 0.25).abs() < f32::EPSILON);
    }
}
