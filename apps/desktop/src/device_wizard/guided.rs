//! The guided Add device (Easy Connect v2): how to connect comes first, then the device, then
//! Connect and Review as in the classic wizard, with one picture checked before saving.
//!
//! No password leaves before the person confirmed where it goes. A search and a label photo
//! only read; a serial number is matched only when a found device reports exactly it; P2P is
//! offered only while the brand has it; and a picture is only asked of a device that passed
//! its test, one channel at a time. Advanced setup opens the classic brand list, which keeps
//! ONVIF, RTSP URLs, cloud tokens and SmartPSS files.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::DeviceCredential;
use vms_application::easy_connect::{BRANDS, connection_options};
use vms_domain::{Channel, Device, DeviceProblem, Site, SiteId, Vendor, VmsError, VmsResult};
use vms_security::SecretString;
use vms_vendors::discovery::Discovered;

use super::{
    DeviceWizard, Field, Step, TestState, WizardMode, cancel_button, form_field, site_for_add,
    watch,
};
use crate::connect_rules::*;
use crate::device_rules::{
    Tested, already_added, already_added_text, cameras_text, default_device_name,
    needs_new_password,
};
use crate::dialog::{Dialog, DialogFrame};
use crate::problem_text::{error_text, preview_text};
use crate::root::{DeviceHealth, Root, input};
use crate::text_input::TextInput;
use crate::theme::*;

/// Step labels of the guided Add device.
pub const GUIDED_STEPS: [&str; 4] = ["Method", "Device", "Connect", "Review"];

/// The guided flow's part of the wizard. Dropped with the dialog.
pub struct Guided {
    pub accounts: Option<crate::account_panel::AccountFlow>,
    pub account_channel: Option<u32>,
    /// Entered through Advanced setup: the classic brand list, Connect and Review.
    pub advanced: bool,
    /// The brand of the account, label or address path, once known.
    pub brand: Option<Vendor>,
    /// Addresses ticked in the search results, in the order ticked.
    pub picked: Vec<String>,
    /// The adapter each ticked address is added with; a device of unknown brand has none
    /// until the person picks one.
    pub adapters: HashMap<String, Vendor>,
    /// The serial number from the label or typed, once read.
    pub serial: Option<String>,
    /// Imou only: the safety code read with the serial number. It fills in only a P2P form the
    /// person chose and is never sent on its own.
    pub code: Option<SecretString>,
    /// The search was started for `serial`: devices that report it come first.
    pub by_serial: bool,
    pub serial_input: Entity<TextInput>,
    pub camera: Option<Arc<()>>,
    manual_serial: bool,
    pub serial_error: Option<SharedString>,
    /// Where Back on Connect goes.
    pub connect_from: Step,
    /// Where Back on the label step goes.
    pub label_from: Step,
    pub bulk: Option<Bulk>,
    pub picture: Picture,
    /// The person agreed to save the device without a picture.
    pub inventory_only: bool,
    _edit: Subscription,
}

impl Guided {
    pub(super) fn new(cx: &mut Context<Root>) -> Self {
        let serial_input = input(cx, "Serial number on the label", false, "");
        let edit = watch(cx, &serial_input, Field::Serial);
        Self {
            accounts: None,
            account_channel: None,
            advanced: false,
            brand: None,
            picked: Vec::new(),
            adapters: HashMap::new(),
            serial: None,
            code: None,
            by_serial: false,
            serial_input,
            camera: None,
            manual_serial: false,
            serial_error: None,
            connect_from: Step::Method,
            label_from: Step::Method,
            bulk: None,
            picture: Picture::default(),
            inventory_only: false,
            _edit: edit,
        }
    }

    /// Connect and Review show the guided parts (method chips, the picture).
    pub fn guides(&self) -> bool {
        !self.advanced
    }

    pub fn importing(&self) -> bool {
        self.bulk.as_ref().is_some_and(|b| b.running.is_some())
    }
}

/// The picture check of Review: one channel, one decoded frame.
#[derive(Default)]
pub struct Picture {
    /// The channel (its device index) checked, and opened after saving.
    pub channel: Option<u32>,
    pub state: PictureState,
    /// The check that counts (a [`Root::next_gen`] number), 0 when none runs.
    generation: u64,
    cancel: Option<Arc<AtomicBool>>,
}

#[derive(Default)]
pub enum PictureState {
    #[default]
    Idle,
    Loading,
    Shown(Arc<RenderImage>),
    Failed {
        problem: DeviceProblem,
        title: String,
        help: String,
    },
}

impl Picture {
    fn shown(&self) -> bool {
        matches!(self.state, PictureState::Shown(_))
    }

    /// Stops a running check and takes the picture down; its image goes to `stale`, which the
    /// frame timer frees.
    pub fn reset(&mut self, stale: &mut Vec<Arc<RenderImage>>) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.generation = 0;
        if let PictureState::Shown(image) = std::mem::take(&mut self.state) {
            stale.push(image);
        }
    }
}

/// Several confirmed devices added with one username and password, one after another.
pub struct Bulk {
    pub items: Vec<Item>,
    allow_unverified: bool,
    latest: Option<(usize, Arc<RenderImage>)>,
    /// The import that runs (a [`Root::next_gen`] number).
    pub running: Option<u64>,
    stop_after_current: bool,
    cancelled: Arc<AtomicBool>,
    /// A new site the first saved device created goes on as an existing one.
    site: Option<(SiteId, Option<Site>)>,
}

pub struct Item {
    pub address: String,
    pub model: Option<String>,
    pub adapter: Vendor,
    pub outcome: ItemOutcome,
    /// What happened, for the line under the address.
    pub line: Option<String>,
    pub help: Option<String>,
    pub verified: Option<Channel>,
}

impl Bulk {
    fn new(items: Vec<Item>) -> Self {
        Self {
            items,
            allow_unverified: false,
            latest: None,
            running: None,
            stop_after_current: false,
            cancelled: Arc::new(AtomicBool::new(false)),
            site: None,
        }
    }

    fn counts(&self) -> ImportCounts {
        import_counts(self.items.iter().map(|i| &i.outcome))
    }
}

/// What a background import of one device ended with.
enum ItemResult {
    Saved(Box<BulkSave>),
    /// Stopped between the test and the save: nothing was saved.
    Stopped,
}

struct BulkSave {
    device: Device,
    channels: Vec<Channel>,
    warnings: Vec<String>,
    picture: Option<(u32, vms_media::Frame)>,
}

fn gateway_origin(root: &Root) -> Option<String> {
    root.app.remote().map(|g| g.origin().to_string())
}

/// The brand chips, for the label step and Enter IP address.
fn brand_chips(
    id: &'static str,
    on: Option<Vendor>,
    cx: &mut Context<Root>,
    pick: fn(&mut Root, Vendor, &mut Window, &mut Context<Root>),
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap(px(6.))
        .children(BRANDS.iter().map(|brand| {
            let brand = *brand;
            let key = format!("{id}-{}", brand.as_str());
            chip(
                SharedString::from(key.clone()),
                brand.label(),
                on == Some(brand),
            )
            .debug_selector(move || key.clone())
            .on_click(cx.listener(move |this, _, window, cx| pick(this, brand, window, cx)))
        }))
}

impl Root {
    fn wizard(&mut self) -> Option<&mut DeviceWizard> {
        match &mut self.dialog {
            Some(Dialog::Device(w)) => Some(w.as_mut()),
            _ => None,
        }
    }

    fn guided(&mut self) -> Option<&mut Guided> {
        self.wizard()?.guided.as_deref_mut()
    }

    pub(crate) fn account_flow_mut(&mut self) -> Option<&mut crate::account_panel::AccountFlow> {
        self.guided()?.accounts.as_mut()
    }

    pub(crate) fn check_account_camera(
        &mut self,
        route: vms_domain::ImportRoute,
        name: String,
        channel: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if route.vendor.uses_serial() {
            return;
        }
        let Some(g) = self.guided() else { return };
        g.connect_from = Step::Account;
        g.brand = Some(route.vendor);
        self.choose_brand(route.vendor, window, cx);
        if let Some(w) = self.wizard() {
            if let Some(g) = &mut w.guided {
                g.account_channel = Some(channel);
            }
            w.host.update(cx, |t, cx| t.set_text(route.host, cx));
            w.name.update(cx, |t, cx| t.set_text(name, cx));
            w.clear_typed_secret(cx);
            w.errors.clear();
        }
        self.refocus_dialog(window, cx);
    }

    /// Opens the guided Add device at `step`, for `brand` when one is known. Find on the
    /// network starts its search at once.
    pub(super) fn open_guided(
        &mut self,
        step: Step,
        brand: Option<Vendor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.app.can_connect_devices() {
            return;
        }
        let adapter = brand
            .and_then(|b| {
                local_methods(&self.app.connection_options(b))
                    .first()
                    .copied()
            })
            .unwrap_or(Vendor::Hikvision);
        let base = Device::new(SiteId::new(), adapter.label(), adapter, "");
        let mut wizard = DeviceWizard::new(
            WizardMode::Add,
            base,
            Step::Method,
            self.local_tz.as_deref(),
            cx,
        );
        let mut guided = Guided::new(cx);
        guided.brand = brand;
        wizard.guided = Some(Box::new(guided));
        self.open_dialog(Dialog::Device(Box::new(wizard)), window, cx);
        match step {
            Step::Method => {}
            Step::Find => self.choose_method(Method::Find, window, cx),
            Step::Label => self.choose_method(Method::Label, window, cx),
            Step::Connect => self.choose_method(Method::Address, window, cx),
            _ => self.go_to(step, window, cx),
        }
    }

    /// Whether new devices can be added over P2P with `adapter` here: on this computer, or
    /// through the gateway it is connected to.
    pub(crate) fn offers_p2p(&self, adapter: Vendor) -> bool {
        label_brand(adapter)
            .is_some_and(|brand| p2p_offered(adapter, &self.app.connection_options(brand)))
    }

    /// "Find on the network" from outside the dialog: the guided search, or the classic
    /// wizard's when that one is chosen in Settings.
    pub fn open_find_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if super::classic_wizard() {
            self.open_add_device(None, window, cx);
            self.find_devices(cx);
        } else {
            self.open_guided(Step::Find, None, window, cx);
        }
    }

    fn go_to(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(w) = self.wizard() {
            w.step = step;
            w.errors.clear();
            w.error = None;
        }
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    pub(crate) fn choose_method(
        &mut self,
        method: Method,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(g) = self.guided() else {
            return;
        };
        g.advanced = method == Method::Advanced;
        match method {
            Method::Account => {
                g.accounts
                    .get_or_insert_with(|| crate::account_panel::AccountFlow::new(cx));
                self.go_to(Step::Account, window, cx);
                self.load_accounts(window, cx);
            }
            Method::Find => {
                g.by_serial = false;
                g.picked.clear();
                self.go_to(Step::Find, window, cx);
                self.find_devices(cx);
            }
            Method::Label | Method::Serial => {
                g.manual_serial = method == Method::Serial;
                g.label_from = Step::Method;
                self.go_to(Step::Label, window, cx);
            }
            Method::Address => {
                g.connect_from = Step::Method;
                let brand = g.brand.unwrap_or(Vendor::Hikvision);
                self.guided_address(brand, window, cx);
            }
            Method::Advanced => self.go_to(Step::Brand, window, cx),
        }
    }

    /// Enter IP address for `brand`: Connect with its recommended local adapter.
    fn guided_address(&mut self, brand: Vendor, window: &mut Window, cx: &mut Context<Self>) {
        let Some(adapter) = local_methods(&self.app.connection_options(brand))
            .first()
            .copied()
        else {
            return;
        };
        if let Some(g) = self.guided() {
            g.brand = Some(brand);
        }
        self.choose_brand(adapter, window, cx);
    }

    fn address_brand(&mut self, brand: Vendor, window: &mut Window, cx: &mut Context<Self>) {
        self.guided_address(brand, window, cx);
    }

    /// The route of an account card.
    pub(crate) fn account_alternative(
        &mut self,
        alternative: Alternative,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match alternative {
            Alternative::Find => self.choose_method(Method::Find, window, cx),
            Alternative::Label(brand) => {
                self.label_brand(brand, window, cx);
                self.choose_method(Method::Label, window, cx);
                if let Some(g) = self.guided() {
                    g.label_from = Step::Account;
                }
            }
        }
    }

    // --- Find on the network ---------------------------------------------------------------

    pub(crate) fn toggle_pick(&mut self, address: String, cx: &mut Context<Self>) {
        let Some(g) = self.guided() else {
            return;
        };
        match g.picked.iter().position(|a| *a == address) {
            Some(at) => {
                g.picked.remove(at);
            }
            None => g.picked.push(address),
        }
        cx.notify();
    }

    /// Ticks every found device that isn't added yet.
    pub(crate) fn pick_all(&mut self, cx: &mut Context<Self>) {
        let addresses: Vec<String> = self
            .found
            .list
            .iter()
            .filter(|d| !self.is_added(&d.address))
            .map(|d| d.address.clone())
            .collect();
        if let Some(g) = self.guided() {
            for address in addresses {
                if !g.picked.contains(&address) {
                    g.picked.push(address);
                }
            }
        }
        cx.notify();
    }

    fn is_added(&self, address: &str) -> bool {
        self.devices
            .iter()
            .any(|d| d.host.trim().eq_ignore_ascii_case(address.trim()))
    }

    /// Stops waiting for the search; its answers are dropped.
    fn cancel_search(&mut self, cx: &mut Context<Self>) {
        self.found.searching = None;
        cx.notify();
    }

    /// On to the destinations, with the adapter of each ticked device that told its brand.
    pub(crate) fn continue_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let found: Vec<Discovered> = self.found.list.clone();
        let Some(g) = self.guided() else {
            return;
        };
        g.picked.retain(|a| found.iter().any(|d| d.address == *a));
        if g.picked.is_empty() {
            return;
        }
        for address in &g.picked {
            if g.adapters.contains_key(address) {
                continue;
            }
            let vendor = found
                .iter()
                .find(|d| d.address == *address)
                .and_then(|d| found_adapter(d.vendor))
                .or_else(|| {
                    // The serial number's brand when it was searched for.
                    g.brand
                        .filter(|_| g.by_serial)
                        .and_then(|b| connection_options(b).local)
                });
            if let Some(vendor) = vendor {
                g.adapters.insert(address.clone(), vendor);
            }
        }
        self.go_to(Step::Destinations, window, cx);
    }

    pub(crate) fn set_adapter(&mut self, address: String, adapter: Vendor, cx: &mut Context<Self>) {
        if let Some(g) = self.guided() {
            g.adapters.insert(address, adapter);
            cx.notify();
        }
    }

    /// "Confirm": one device goes to Connect with its address, several to the import.
    /// EZVIZ cameras each have their own code, so they are added one at a time.
    pub(crate) fn confirm_destinations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.found.list.clone();
        let Some(g) = self.guided() else {
            return;
        };
        let chosen: Vec<(String, Vendor)> = g
            .picked
            .iter()
            .filter_map(|a| Some((a.clone(), *g.adapters.get(a)?)))
            .collect();
        if chosen.len() != g.picked.len() || chosen.is_empty() {
            return;
        }
        let shared: Vec<&(String, Vendor)> =
            chosen.iter().filter(|(_, v)| *v != Vendor::Ezviz).collect();
        if chosen.len() == 1 || shared.is_empty() {
            let (address, adapter) = chosen[0].clone();
            g.connect_from = Step::Destinations;
            g.brand = label_brand(adapter).or(g.brand);
            self.choose_brand(adapter, window, cx);
            if let Some(w) = self.wizard() {
                w.host.update(cx, |t, cx| t.set_text(address, cx));
                w.errors.clear();
            }
            self.refocus_dialog(window, cx);
            return;
        }
        let items = shared
            .into_iter()
            .map(|(address, adapter)| Item {
                address: address.clone(),
                model: found
                    .iter()
                    .find(|d| d.address == *address)
                    .and_then(|d| d.model.clone()),
                adapter: *adapter,
                outcome: ItemOutcome::Waiting,
                line: None,
                help: None,
                verified: None,
            })
            .collect();
        g.bulk = Some(Bulk::new(items));
        let sites: Vec<SiteId> = self.sites.iter().map(|s| s.id.clone()).collect();
        let choice = crate::device_rules::preselect_site(&sites, self.last_site.as_ref());
        if let Some(w) = self.wizard() {
            w.site_choice = choice;
            let user = w.user.read(cx).text();
            if user.trim().is_empty() {
                w.user.update(cx, |t, cx| t.set_text("admin", cx));
            }
        }
        self.go_to(Step::Bulk, window, cx);
    }

    // --- Label: QR photo or typed serial number ----------------------------------------------

    fn label_brand(&mut self, brand: Vendor, window: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = self.guided() else {
            return;
        };
        if g.brand != Some(brand) {
            g.camera = None;
            g.serial = None;
            g.code = None;
            g.serial_error = None;
        }
        g.brand = Some(brand);
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    fn toggle_label_camera(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = self.guided() else { return };
        if g.camera.take().is_some() {
            cx.notify();
            return;
        }
        let Some(brand) = g.brand else { return };
        let session = Arc::new(());
        let active = Arc::downgrade(&session);
        g.camera = Some(session);
        g.serial_error = None;
        self.refocus_dialog(window, cx);
        cx.notify();
        cx.spawn_in(window, async move |root, cx| {
            let lifetime = active.clone();
            let answer = cx
                .background_executor()
                .spawn(async move { crate::label_qr::scan_camera(brand, lifetime) })
                .await;
            let _ = root.update_in(cx, |root, window, cx| {
                let Some(g) = root.guided() else { return };
                if active.strong_count() == 0 {
                    return;
                }
                g.camera = None;
                match answer {
                    Ok(label) => {
                        g.serial = Some(label.serial);
                        g.code = label.code.map(SecretString::new);
                    }
                    Err(message) => g.serial_error = Some(message.into()),
                }
                root.refocus_dialog(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_guided_photo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_open {
            return;
        }
        let generation = self.next_gen();
        let Some(w) = self.wizard() else {
            return;
        };
        let Some(brand) = w.guided.as_ref().and_then(|g| g.brand) else {
            return;
        };
        if w.step != Step::Label || w.photo_scan.is_some() {
            return;
        }
        w.photo_scan = Some(generation);
        self.picker_open = true;
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose label photo".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picker.await;
            let current = this.update(cx, |root, cx| {
                root.picker_open = false;
                cx.notify();
                matches!(&root.dialog, Some(Dialog::Device(w)) if w.photo_scan == Some(generation))
            });
            if !matches!(current, Ok(true)) {
                return;
            }
            let result = match answer {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    cx.background_executor()
                        .spawn(async move { crate::label_qr::scan(&paths[0], brand).map(Some) })
                        .await
                }
                Ok(Err(_)) => Err("Couldn't open the photo picker. Try again."),
                _ => Ok(None),
            };
            let _ = this.update_in(cx, |root, window, cx| {
                let Some(w) = root.wizard() else {
                    return;
                };
                if w.photo_scan != Some(generation) {
                    return;
                }
                w.photo_scan = None;
                let Some(g) = w.guided.as_deref_mut() else {
                    return;
                };
                if w.step == Step::Label && g.brand == Some(brand) {
                    match result {
                        Ok(Some(label)) => {
                            g.serial = Some(label.serial);
                            g.code = label.code.map(SecretString::new);
                            g.serial_error = None;
                        }
                        Err(why) => g.serial_error = Some(why.into()),
                        Ok(None) => {}
                    }
                }
                root.refocus_dialog(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn use_typed_serial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = self.guided() else {
            return;
        };
        if g.brand.is_none() {
            return;
        }
        g.camera = None;
        let typed = g.serial_input.read(cx).text().trim().to_ascii_uppercase();
        match vms_domain::validate_device_serial(&typed) {
            Ok(()) => {
                g.serial = Some(typed);
                g.code = None;
                g.serial_error = None;
                g.serial_input.update(cx, |t, cx| t.set_text("", cx));
            }
            Err(e) => {
                g.serial_error = Some(crate::problem_text::message(&e).into());
                let focus = g.serial_input.focus_handle(cx);
                window.focus(&focus);
            }
        }
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    fn clear_serial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(g) = self.guided() {
            g.serial = None;
            g.code = None;
            g.serial_error = None;
        }
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    /// A route for the serial number, picked by the person: nothing is sent before Connect.
    pub(crate) fn label_route(
        &mut self,
        route: Route,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p2p_ok = matches!(route, Route::P2p(adapter) if self.offers_p2p(adapter));
        let Some(g) = self.guided() else {
            return;
        };
        let Some(serial) = g.serial.clone() else {
            return;
        };
        match route {
            Route::Local => {
                g.by_serial = true;
                g.picked.clear();
                self.go_to(Step::Find, window, cx);
                self.find_devices(cx);
            }
            Route::P2p(adapter) => {
                if !p2p_ok {
                    return;
                }
                g.connect_from = Step::Label;
                // Only a P2P form takes the code read from the label.
                let code = g
                    .code
                    .as_ref()
                    .filter(|_| adapter == Vendor::Imou)
                    .map(|c| c.expose().to_string());
                self.choose_brand(adapter, window, cx);
                if let Some(w) = self.wizard() {
                    w.host.update(cx, |t, cx| t.set_text(serial, cx));
                    if let Some(code) = code {
                        w.pass.update(cx, |t, cx| t.set_text(code, cx));
                    }
                    w.errors.clear();
                }
                self.refocus_dialog(window, cx);
            }
        }
    }

    fn label_to_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let brand = self
            .guided()
            .and_then(|g| {
                g.connect_from = Step::Label;
                g.brand
            })
            .unwrap_or(Vendor::Hikvision);
        self.guided_address(brand, window, cx);
    }

    /// "Only have the serial number?" on Connect: the label step for the brand.
    fn connect_to_label(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let brand = self.wizard().and_then(|w| {
            w.clear_typed_secret(cx);
            let brand = w.guided.as_ref().and_then(|g| g.brand);
            brand.or_else(|| label_brand(w.base.vendor))
        });
        if let Some(brand) = brand {
            self.label_brand(brand, window, cx);
        }
        if let Some(g) = self.guided() {
            g.label_from = Step::Connect;
        }
        self.go_to(Step::Label, window, cx);
    }

    // --- Import of several devices ---------------------------------------------------------

    pub(crate) fn start_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.secrets_ok {
            return;
        }
        let generation = self.next_gen();
        let sites = self.sites.clone();
        let Some(w) = self.wizard() else {
            return;
        };
        if w.step != Step::Bulk {
            return;
        }
        let Some(bulk) = w.guided.as_ref().and_then(|g| g.bulk.as_ref()) else {
            return;
        };
        if bulk.running.is_some() {
            return;
        }
        let queued = bulk
            .items
            .iter()
            .any(|i| i.outcome == ItemOutcome::Waiting || retries(&i.outcome));
        if !queued {
            return;
        }
        w.errors.clear();
        w.error = None;
        let mut errors: Vec<(Field, SharedString)> = Vec::new();
        if w.user.read(cx).text().trim().is_empty() {
            errors.push((Field::User, "Enter the username".into()));
        }
        if w.pass.read(cx).text().is_empty() {
            errors.push((Field::Pass, "Enter the password".into()));
        }
        let created = bulk.site.clone();
        let site = match created {
            Some(site) => Some(site),
            None => site_for_add(&sites, w, &mut errors, cx),
        };
        if !errors.is_empty() {
            let focus = w.show_errors(errors, cx);
            window.focus(&focus);
            cx.notify();
            return;
        }
        let Some(bulk) = w.guided.as_mut().and_then(|g| g.bulk.as_mut()) else {
            return;
        };
        bulk.site = site;
        bulk.stop_after_current = false;
        bulk.cancelled = Arc::new(AtomicBool::new(false));
        bulk.running = Some(generation);
        for item in &mut bulk.items {
            if retries(&item.outcome) {
                item.outcome = ItemOutcome::Waiting;
                item.line = None;
                item.help = None;
            }
        }
        self.bulk_next(generation, window, cx);
        // The account fields give way to the progress: focus follows what is shown.
        self.refocus_dialog(window, cx);
    }

    /// Adds the next waiting device of the import, or ends it. A device already added (by
    /// address) is counted as such without sending it anything.
    fn bulk_next(&mut self, generation: u64, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session_gen;
        let app = self.app.clone();
        let devices = self.devices.clone();
        let Some(w) = self.wizard() else {
            return;
        };
        let user = w.user.read(cx).text().trim().to_string();
        let pass = w.pass.read(cx).text();
        let Some(bulk) = w.guided.as_mut().and_then(|g| g.bulk.as_mut()) else {
            return;
        };
        if bulk.running != Some(generation) {
            return;
        }
        let Some((site_id, new_site)) = bulk.site.clone() else {
            return;
        };
        let next = loop {
            let waiting = bulk
                .items
                .iter()
                .position(|i| i.outcome == ItemOutcome::Waiting);
            let Some(at) = waiting.filter(|_| !bulk.stop_after_current) else {
                break None;
            };
            let item = &mut bulk.items[at];
            let draft = Device::new(
                site_id.clone(),
                item.adapter.label(),
                item.adapter,
                item.address.clone(),
            );
            match already_added(&devices, &draft, None) {
                Some(name) => {
                    item.outcome = ItemOutcome::Duplicate;
                    item.line = Some(already_added_text(name));
                }
                None => {
                    item.outcome = ItemOutcome::Running;
                    break Some((at, draft, bulk.cancelled.clone(), bulk.allow_unverified));
                }
            }
        };
        let Some((at, draft, stop, allow_unverified)) = next else {
            bulk.running = None;
            let counts = bulk.counts();
            self.set_status(import_line(counts), counts.failed > 0);
            self.refocus_dialog(window, cx);
            cx.notify();
            return;
        };
        let credential = DeviceCredential::new(user.clone(), pass);
        let host = draft.host.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    import_one(&app, draft, &credential, new_site, &stop, allow_unverified)
                })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                root.finish_bulk_item(session, generation, at, &host, &user, result, window, cx)
            });
        })
        .detach();
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_bulk_item(
        &mut self,
        session: u64,
        generation: u64,
        at: usize,
        host: &str,
        user: &str,
        result: VmsResult<ItemResult>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The device counted the attempt, whatever became of the dialog.
        match &result {
            Err(e)
                if matches!(
                    e.device_problem(),
                    DeviceProblem::CredentialsRejected { .. }
                ) =>
            {
                self.refusals.sent(host, user);
            }
            Ok(ItemResult::Saved(..)) => self.refusals.passed(host, user),
            _ => {}
        }
        if session != self.session_gen {
            return;
        }
        if let Ok(ItemResult::Saved(saved)) = &result {
            let BulkSave {
                device, warnings, ..
            } = saved.as_ref();
            // A test that passed lets saved passwords at this address sign in again.
            self.refusals
                .lift_address(&self.devices, &device.host, device.rtsp_port);
            self.reload();
            self.last_site = Some(device.site_id.clone());
            let health = if warnings.is_empty() {
                DeviceHealth::Ok
            } else {
                DeviceHealth::Warn(warnings.clone())
            };
            self.device_health.insert(device.id.clone(), health);
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let Some(bulk) = w.guided.as_mut().and_then(|g| g.bulk.as_mut()) else {
            return;
        };
        if bulk.running != Some(generation) {
            return;
        }
        let Some(item) = bulk.items.get_mut(at) else {
            return;
        };
        match result {
            Ok(ItemResult::Saved(saved)) => {
                let BulkSave {
                    device,
                    channels,
                    picture,
                    ..
                } = *saved;
                item.outcome = ItemOutcome::Saved;
                if let Some((index, frame)) = picture
                    && let Some(image) = crate::tile::to_render_image(&frame)
                {
                    item.verified = channels.iter().find(|ch| ch.index == index).cloned();
                    if let Some((_, previous)) = bulk.latest.replace((at, image)) {
                        self.rec.stale_thumbs.push(previous);
                    }
                }
                item.line = Some(format!(
                    "Saved as {} · {} · {}",
                    device.name,
                    cameras_text(channels.len()),
                    if item.verified.is_some() {
                        "Picture received"
                    } else {
                        "Video unverified"
                    }
                ));
                // The new site exists now: the next devices join it.
                if let Some((id, Some(_))) = &bulk.site {
                    let id = id.clone();
                    bulk.site = Some((id.clone(), None));
                    w.site_choice = Some(crate::device_rules::SiteChoice::Existing(id));
                }
            }
            Ok(ItemResult::Stopped) => item.outcome = ItemOutcome::Waiting,
            Err(e) => {
                let duplicate = matches!(&e, VmsError::Validation(m)
                    if m.starts_with("this device is already added")
                        || m.starts_with("a device with this host"));
                if duplicate {
                    item.outcome = ItemOutcome::Duplicate;
                    item.line = Some(crate::problem_text::message(&e));
                } else {
                    let problem = e.device_problem();
                    if crate::device_rules::refused_sign_in(&problem)
                        || problem == DeviceProblem::AccessDenied
                    {
                        bulk.stop_after_current = true;
                        w.pass.update(cx, |field, cx| field.set_text("", cx));
                        w.error = Some((
                            "Import paused".into(),
                            "The recorder refused access. Check the login before continuing with the remaining devices.".into(),
                        ));
                    }
                    let (title, help) = error_text(
                        &e,
                        item.adapter,
                        &item.address,
                        crate::device_rules::WEB_PORT,
                        crate::device_rules::VIDEO_PORT,
                        false,
                    );
                    let blocked = needs_new_password(&problem);
                    item.outcome = ItemOutcome::Failed { blocked };
                    item.line = Some(title);
                    item.help = Some(if blocked {
                        format!("{help} Change the password to try this device again.")
                    } else {
                        help
                    });
                }
            }
        }
        self.bulk_next(generation, window, cx);
    }

    fn stop_bulk(&mut self, cx: &mut Context<Self>) {
        if let Some(bulk) = self.guided().and_then(|g| g.bulk.as_mut()) {
            bulk.stop_after_current = true;
            cx.notify();
        }
    }

    fn show_imported(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(channel) = self
            .guided()
            .and_then(|g| g.bulk.as_ref())
            .filter(|bulk| bulk.running.is_none())
            .and_then(|bulk| bulk.items.get(at)?.verified.clone())
        else {
            return;
        };
        self.close_dialog(window, cx);
        self.place_new_cameras(&[channel], window, cx);
    }

    // --- The picture of Review -------------------------------------------------------------

    /// Asks the tested device for one decoded frame of `channel`. A running check of another
    /// channel stops first; only one stream opens at a time.
    pub(crate) fn start_picture(
        &mut self,
        channel: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.next_gen();
        let session = self.session_gen;
        let app = self.app.clone();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.step != Step::Review || w.saving.is_some() {
            return;
        }
        let TestState::Passed(tested) = &w.test else {
            return;
        };
        if tested.probe.management_refused || !preview_allowed(tested.probe.rtsp) {
            return;
        }
        let Some(g) = w.guided.as_deref_mut().filter(|g| g.guides()) else {
            return;
        };
        if matches!(&g.picture.state, PictureState::Failed { problem, .. } if !preview_retry_allowed(problem))
        {
            return;
        }
        g.inventory_only = false;
        g.picture.reset(&mut self.rec.stale_thumbs);
        let cancel = Arc::new(AtomicBool::new(false));
        g.picture = Picture {
            channel: Some(channel),
            state: PictureState::Loading,
            generation,
            cancel: Some(cancel.clone()),
        };
        let (draft, credential, probe) = (
            tested.draft.clone(),
            tested.credential.clone(),
            tested.probe.clone(),
        );
        let host = draft.host.clone();
        let user = credential
            .as_ref()
            .map_or_else(String::new, |c| c.username.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    app.preview_device(&draft, credential.as_ref(), &probe, channel, &cancel)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                root.finish_picture(session, generation, &host, &user, result, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_picture(
        &mut self,
        session: u64,
        generation: u64,
        host: &str,
        user: &str,
        result: VmsResult<vms_media::Frame>,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = &result
            && matches!(
                e.device_problem(),
                DeviceProblem::CredentialsRejected { .. }
            )
        {
            self.refusals.sent(host, user);
        }
        if session != self.session_gen {
            return;
        }
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        let TestState::Passed(tested) = &w.test else {
            return;
        };
        let Some(g) = w.guided.as_deref_mut() else {
            return;
        };
        if g.picture.generation != generation || generation == 0 {
            return;
        }
        g.picture.cancel = None;
        let vendor = tested.draft.vendor;
        let name = g
            .picture
            .channel
            .and_then(|i| tested.probe.channels.iter().find(|c| c.index == i))
            .map_or_else(|| "this channel".to_string(), |c| c.name.clone());
        g.picture.state = match result.map(|frame| crate::tile::to_render_image(&frame)) {
            Ok(Some(image)) => PictureState::Shown(image),
            Ok(None) => PictureState::Failed {
                problem: DeviceProblem::Other,
                title: format!("No picture from {name}"),
                help: "The frame couldn't be shown. Try again, or pick another channel.".into(),
            },
            Err(e) => {
                let (title, help) = preview_text(&e, vendor, &name);
                PictureState::Failed {
                    problem: e.device_problem(),
                    title,
                    help,
                }
            }
        };
        cx.notify();
    }

    fn pick_picture_channel(&mut self, index: u32, window: &mut Window, cx: &mut Context<Self>) {
        let same = self
            .guided()
            .is_some_and(|g| g.picture.channel == Some(index));
        if !same {
            self.start_picture(index, window, cx);
        }
    }

    fn toggle_inventory_only(&mut self, cx: &mut Context<Self>) {
        let busy = self.wizard().is_some_and(|w| w.saving.is_some());
        if let Some(g) = self.guided().filter(|_| !busy) {
            g.inventory_only = !g.inventory_only;
            cx.notify();
        }
    }

    /// Dropping the test cancels the probe and releases its gateway reservation.
    pub(crate) fn stop_test(&mut self, cx: &mut Context<Self>) {
        if let Some(w) = self.wizard()
            && w.running()
        {
            w.test = TestState::Idle;
            w.stale = false;
            cx.notify();
        }
    }

    // --- Frames ----------------------------------------------------------------------------

    pub(super) fn method_frame(&self, cx: &mut Context<Self>) -> DialogFrame {
        let gateway = gateway_origin(self);
        let methods = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(METHODS.map(|method| {
                let key = format!("wizard-method-{}", method.key());
                let icon_path = match method {
                    Method::Account => crate::assets::ICON_USERS,
                    Method::Find => crate::assets::ICON_SEARCH,
                    Method::Label => crate::assets::ICON_CAMERA,
                    Method::Serial => crate::assets::ICON_DEVICE,
                    Method::Address => crate::assets::ICON_DEVICE,
                    Method::Advanced => crate::assets::ICON_SLIDERS,
                };
                div()
                    .id(SharedString::from(key.clone()))
                    .debug_selector(move || key.clone())
                    .w_full()
                    .min_h(px(56.))
                    .px(px(14.))
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .rounded(px(RADIUS_L))
                    .border_1()
                    .border_color(hairline())
                    .bg(rgb(colors().raised))
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(rgb(colors().selected))
                            .border_color(rgb(colors().accent))
                    })
                    .child(icon(icon_path).text_color(rgb(colors().accent_ink)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(heading(method.title()))
                            .child(hint(method.caption())),
                    )
                    .child(icon(crate::assets::ICON_CHEVRON_RIGHT).text_color(rgb(colors().muted)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_method(method, window, cx)
                    }))
            }));
        DialogFrame::new("Add connection")
            .width(560.)
            .steps(&GUIDED_STEPS, 0)
            .body_id(("wizard-body", 10usize))
            .when_some(self.secrets_notice(), |f, n| f.child(n))
            .child(meta(add_context(gateway.as_deref())))
            .child(methods)
            .footer_left(
                button("wizard-method-advanced", Method::Advanced.title())
                    .min_h(px(40.))
                    .debug_selector(|| "wizard-method-advanced".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.choose_method(Method::Advanced, window, cx)
                    })),
            )
            .footer_right(cancel_button(false, cx))
    }

    pub(crate) fn start_account_site(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self.wizard() else { return };
        if w.step != Step::Account || w.busy() {
            return;
        }
        w.site_choice = Some(crate::device_rules::SiteChoice::New);
        for input in [&w.site_name, &w.site_latitude, &w.site_longitude] {
            input.update(cx, |t, cx| t.set_text("", cx));
        }
        self.go_to(Step::AccountSite, window, cx);
    }

    pub(super) fn account_site_frame(
        &self,
        w: &DeviceWizard,
        cx: &mut Context<Self>,
    ) -> DialogFrame {
        let saving = w.saving.is_some();
        let save = if saving {
            primary_busy("account-site-create", "Saving…")
        } else {
            primary("account-site-create", "Create site")
                .debug_selector(|| "account-site-create".into())
                .on_click(cx.listener(|this, _, window, cx| this.save_account_site(window, cx)))
        };
        DialogFrame::new("Add site")
            .width(500.)
            .body_id(("wizard-body", 16usize))
            .child(hint("Create a site for the account and its cameras. You can link the account after saving."))
            .child(form_field("Site name", &w.site_name, w.errors.get(&Field::SiteName)))
            .child(form_field("Time zone", &w.site_tz, w.errors.get(&Field::SiteTz)))
            .when_some(w.error.clone(), |f, (title, help)| f.child(notice(NoticeKind::Error, title, help)))
            .when(!saving, |f| f.footer_left(self.back_button(cx)))
            .footer_right(cancel_button(saving, cx))
            .footer_right(save)
    }

    pub(super) fn save_account_site(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        if w.step != Step::AccountSite || w.busy() {
            return;
        }
        let mut errors = Vec::new();
        let site = site_for_add(&self.sites, w, &mut errors, cx);
        if !errors.is_empty() {
            window.focus(&w.show_errors(errors, cx));
            cx.notify();
            return;
        }
        let Some((_, Some(site))) = site else { return };
        w.saving = Some(generation);
        w.error = None;
        let session = self.session_gen;
        let app = self.app.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { app.create_site(site) })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                if session != root.session_gen {
                    return;
                }
                let Some(w) = root.wizard() else { return };
                if w.saving != Some(generation) {
                    return;
                }
                w.saving = None;
                match result {
                    Ok(site) => {
                        w.site_choice =
                            Some(crate::device_rules::SiteChoice::Existing(site.id.clone()));
                        root.last_site = Some(site.id.clone());
                        if !root.sites.iter().any(|s| s.id == site.id) {
                            root.sites.push(site);
                        }
                        root.go_to(Step::Account, window, cx);
                    }
                    Err(error) => {
                        w.error = Some((
                            "Could not create site".into(),
                            crate::problem_text::message(&error).into(),
                        ));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn account_frame(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> DialogFrame {
        let flow = w.guided.as_ref().and_then(|g| g.accounts.as_ref());
        if let Some(flow) = flow
            && let Some(panel) = self.account_panel(flow, cx)
        {
            let others: Vec<_> = self.account_cards(
                |provider| flow.lists_accounts() && !flow.covers(provider),
                cx,
            );
            return DialogFrame::new("Connect an existing account")
                .width(620.)
                .body_id(("wizard-body", 11usize))
                .child(panel)
                .when(!others.is_empty(), |f| {
                    f.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(label("Without a sign-in here"))
                            .children(others),
                    )
                })
                .footer_left(self.back_button(cx))
                .footer_right(cancel_button(flow.busy(), cx));
        }
        let cards = self.account_cards(|_| true, cx);
        DialogFrame::new("Connect an account")
            .width(560.)
            .steps(&GUIDED_STEPS, 1)
            .body_id(("wizard-body", 11usize))
            .child(notice(
                NoticeKind::Info,
                "Accounts aren't verified in Unified VMS yet",
                "No account sign-in is offered until it has been tested with each vendor. Every \
                 brand below has a way to add its devices today.",
            ))
            .child(div().flex().flex_col().gap(px(10.)).children(cards))
            .footer_left(self.back_button(cx))
            .footer_right(cancel_button(false, cx))
    }

    /// The cards of the vendors `show` keeps: why there is no sign-in and what works.
    fn account_cards(
        &self,
        show: impl Fn(vms_domain::AccountProvider) -> bool,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        account_cards(|b| self.app.connection_options(b))
            .into_iter()
            .filter(|card| account_provider(card.brand).is_some_and(&show))
            .map(|card| {
                let key = format!("wizard-account-{}", card.brand.as_str());
                let alternative = card.alternative;
                let mark = match brand_logo(card.brand, BrandLogoSize::Inline) {
                    Some(logo) => logo.into_any_element(),
                    None => heading(card.brand.label()).into_any_element(),
                };
                div()
                    .id(SharedString::from(key.clone()))
                    .debug_selector(move || key.clone())
                    .w_full()
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .rounded(px(RADIUS_L))
                    .border_1()
                    .border_color(hairline())
                    .bg(rgb(colors().raised))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(mark)
                            .child(status_pill(
                                "Account sign-in not available yet",
                                colors().warn,
                                true,
                            )),
                    )
                    .child(heading(card.account))
                    .child(hint(card.reason))
                    .child(
                        div().pt(px(4.)).child(
                            button(
                                SharedString::from(format!(
                                    "wizard-account-alt-{}",
                                    card.brand.as_str()
                                )),
                                alternative.label(),
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.account_alternative(alternative, window, cx)
                                },
                            )),
                        ),
                    )
            })
            .collect()
    }

    fn back_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        button("wizard-back", "Back")
            .on_click(cx.listener(|this, _, window, cx| this.wizard_back(window, cx)))
    }

    pub(super) fn find_frame(&self, g: &Guided, cx: &mut Context<Self>) -> DialogFrame {
        let found = &self.found;
        let busy = found.searching.is_some();
        let gateway = gateway_origin(self);
        let serial = g.serial.as_deref().filter(|_| g.by_serial);
        let (rows, matched): (Vec<&Discovered>, usize) = match (serial, g.brand) {
            (Some(serial), Some(brand)) => {
                let (exact, others) = serial_matches(&found.list, brand, serial);
                let n = exact.len();
                (exact.into_iter().chain(others).collect(), n)
            }
            _ => (found.list.iter().collect(), 0),
        };
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(heading(match serial {
                        Some(serial) => format!("Looking for {}", mask_serial(serial)),
                        None => "Devices that answered".to_string(),
                    }))
                    .child(hint(scan_context(gateway.as_deref()))),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(if busy {
                        text_button("find-cancel", "Cancel search")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_search(cx)))
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(if busy {
                        primary_busy("find-devices", "Searching…")
                            .debug_selector(|| "find-devices-btn".into())
                    } else {
                        button("find-devices", "Search again")
                            .debug_selector(|| "find-devices-btn".into())
                            .on_click(cx.listener(|this, _, _, cx| this.find_devices(cx)))
                    }),
            );
        let list = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(rows.iter().enumerate().map(|(i, dev)| {
                let added = self.is_added(&dev.address);
                let on = g.picked.contains(&dev.address);
                let address = dev.address.clone();
                let tag = if added {
                    "Already added"
                } else if i < matched {
                    "Serial number matches"
                } else if dev.vendor.is_none() {
                    "Brand not recognized"
                } else {
                    ""
                };
                div()
                    .id(("guided-found", i))
                    .debug_selector(move || format!("guided-found-{i}"))
                    .min_h(px(44.))
                    .px(px(12.))
                    .py(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .rounded(px(RADIUS_L))
                    .border_1()
                    .border_color(if on { rgb(colors().accent) } else { hairline() })
                    .bg(rgb(colors().raised))
                    .when(!added, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(rgb(colors().hover)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_pick(address.clone(), cx)
                            }))
                    })
                    .child(
                        checkbox(("guided-pick", i), "", on && !added)
                            .when(added, |c| c.opacity(0.4).cursor_default()),
                    )
                    .when_some(
                        dev.vendor
                            .and_then(|v| brand_logo(v, BrandLogoSize::Compact)),
                        |row, logo| {
                            row.child(
                                div()
                                    .flex_none()
                                    .w(px(86.))
                                    .flex()
                                    .items_center()
                                    .child(logo),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .clip_line()
                                    .font_family(MONO)
                                    .text_size(px(12.))
                                    .child(dev.address.clone()),
                            )
                            .child(hint(found_line(dev)).clip_line()),
                    )
                    .when(!tag.is_empty(), |d| d.child(meta(tag).flex_none()))
            }));
        let searched = found.searched && !busy;
        let nothing = searched && found.error.is_none() && found.list.is_empty();
        let no_match = searched && serial.is_some() && matched == 0;
        let options = g.brand.map(|b| self.app.connection_options(b));
        let picked = g.picked.len();
        let primary_button = if picked == 0 {
            primary_disabled("wizard-primary", "Continue")
        } else {
            primary(
                "wizard-primary",
                if picked == 1 {
                    "Continue with 1 device".to_string()
                } else {
                    format!("Continue with {picked} devices")
                },
            )
            .on_click(cx.listener(|this, _, window, cx| this.continue_picked(window, cx)))
        };
        DialogFrame::new("Find on the network")
            .width(560.)
            .steps(&GUIDED_STEPS, 1)
            .body_id(("wizard-body", 12usize))
            .child(header)
            .when_some(found.error.clone(), |f, e| {
                f.child(notice(
                    NoticeKind::Warn,
                    "The network couldn't be searched",
                    e,
                ))
            })
            .when(no_match, |f| {
                f.child(notice(
                    NoticeKind::Warn,
                    format!(
                        "No device here reported {}",
                        serial.map(mask_serial).unwrap_or_default()
                    ),
                    "Many devices don't tell their serial number to a search. Pick it below if \
                     you know its address, or enter the IP address.",
                ))
                .when_some(
                    options
                        .as_ref()
                        .and_then(|o| off_network_help(o, gateway.is_some())),
                    |f, help| f.child(hint(help)),
                )
            })
            .when(nothing, |f| {
                f.child(hint(
                    "No device answered. Devices on another network segment (VLAN) don't answer \
                     a search: enter the IP address instead.",
                ))
            })
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .when(!found.list.is_empty(), |d| {
                        d.child(
                            text_button("guided-pick-all", "Select all")
                                .on_click(cx.listener(|this, _, _, cx| this.pick_all(cx))),
                        )
                    })
                    .child(
                        text_button("guided-to-address", "Enter IP address").on_click(
                            cx.listener(|this, _, window, cx| this.label_to_address(window, cx)),
                        ),
                    ),
            )
            .footer_left(self.back_button(cx))
            .footer_right(cancel_button(false, cx))
            .footer_right(primary_button)
    }

    pub(super) fn destinations_frame(&self, g: &Guided, cx: &mut Context<Self>) -> DialogFrame {
        let rows = g.picked.iter().enumerate().map(|(i, address)| {
            let found = self.found.list.iter().find(|d| d.address == *address);
            let adapter = g.adapters.get(address).copied();
            let model = found.and_then(|d| d.model.clone());
            let shared = g.picked.len() > 1;
            let row = div()
                .w_full()
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .border_1()
                .border_color(hairline())
                .rounded(px(RADIUS_L))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_none()
                                .font_family(MONO)
                                .text_size(px(13.))
                                .child(address.clone()),
                        )
                        .child(
                            hint(match (adapter, &model) {
                                (Some(a), Some(m)) => {
                                    format!("{} · {m}", local_method_text(a, true).0)
                                }
                                (Some(a), None) => local_method_text(a, true).0.to_string(),
                                (None, Some(m)) => m.clone(),
                                (None, None) => "Brand not recognized".to_string(),
                            })
                            .flex_1()
                            .clip_line(),
                        )
                        .when(shared && adapter == Some(Vendor::Ezviz), |d| {
                            d.child(meta("Added on its own").flex_none())
                        }),
                );
            if found.and_then(|d| d.vendor).is_some() {
                return row;
            }
            let address = address.clone();
            row.child(label("Add it as"))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(FOUND_CHOICES.map(|vendor| {
                            let address = address.clone();
                            chip(
                                SharedString::from(format!("guided-as-{i}-{}", vendor.as_str())),
                                vendor.label(),
                                adapter == Some(vendor),
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.set_adapter(address.clone(), vendor, cx),
                            ))
                        })),
                )
        });
        let ready = !g.picked.is_empty() && g.picked.iter().all(|a| g.adapters.contains_key(a));
        let ezviz = g.picked.len() > 1
            && g.picked
                .iter()
                .any(|a| g.adapters.get(a) == Some(&Vendor::Ezviz));
        let n = g.picked.len();
        DialogFrame::new("Confirm where the password goes")
            .width(560.)
            .steps(&GUIDED_STEPS, 1)
            .body_id(("wizard-body", 13usize))
            .child(notice(
                NoticeKind::Info,
                if n == 1 {
                    "Only this address gets the password".to_string()
                } else {
                    format!("Only these {n} addresses get the password")
                },
                "The username and password you type next go only to the addresses below, one \
                 device at a time. Nothing has been sent yet.",
            ))
            .child(div().flex().flex_col().gap(px(8.)).children(rows))
            .when(ezviz, |f| {
                f.child(notice(
                    NoticeKind::Warn,
                    "EZVIZ cameras each have their own verification code",
                    "Add them one at a time from the search. They are left out of this import.",
                ))
            })
            .footer_left(self.back_button(cx))
            .footer_right(cancel_button(false, cx))
            .footer_right(if ready {
                primary("wizard-primary", "Confirm and continue").on_click(
                    cx.listener(|this, _, window, cx| this.confirm_destinations(window, cx)),
                )
            } else {
                primary_disabled("wizard-primary", "Confirm and continue")
            })
    }

    pub(super) fn label_frame(
        &self,
        w: &DeviceWizard,
        g: &Guided,
        cx: &mut Context<Self>,
    ) -> DialogFrame {
        let gateway = gateway_origin(self).is_some();
        let reading = w.photo_scan.is_some();
        let options = g.brand.map(|b| self.app.connection_options(b));
        let (marks, at) = w.marks(Step::Label);
        let mut frame = DialogFrame::new(if g.manual_serial {
            Method::Serial.title()
        } else {
            Method::Label.title()
        })
        .width(520.)
        .steps(marks, at)
        .body_id(("wizard-body", 14usize))
        .when_some(self.import_notice(w, cx), |f, n| f.child(n))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(label("Brand on the label"))
                .child(brand_chips(
                    "guided-label-brand",
                    g.brand,
                    cx,
                    |root, brand, window, cx| root.label_brand(brand, window, cx),
                )),
        );
        let Some(options) = options else {
            return frame
                .child(hint(
                    "Pick the brand first: each brand's labels read differently.",
                ))
                .footer_left(self.back_button(cx))
                .footer_right(cancel_button(false, cx));
        };
        match &g.serial {
            None => {
                if g.camera.is_some() {
                    return frame.child(hint("Point this computer's camera at one device label. Scanning stops after 20 seconds."))
                        .child(button("stop-label-camera", "Stop camera").on_click(cx.listener(|this, _, window, cx| this.toggle_label_camera(window, cx))))
                        .footer_left(self.back_button(cx))
                        .footer_right(cancel_button(false, cx));
                }
                frame = frame
                    .when(!g.manual_serial, |frame| frame.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(button("scan-label-camera", "Scan with this computer's camera")
                                .when(!reading, |b| b.on_click(cx.listener(|this, _, window, cx| this.toggle_label_camera(window, cx)))))
                            .child(
                                button(
                                    "guided-label-photo",
                                    if reading {
                                        "Reading label…"
                                    } else {
                                        "Choose label photo…"
                                    },
                                )
                                .debug_selector(|| "guided-label-photo".into())
                                .when(!reading, |b| {
                                    b.on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_guided_photo(window, cx)
                                    }))
                                }),
                            )
                            .child(hint(
                                "Images are read on this computer and are never uploaded or saved.",
                            )),
                    ))
                    .child(
                        form_field(
                            if g.manual_serial { "Serial number (SN)" } else { "Or type the serial number (SN)" },
                            &g.serial_input,
                            g.serial_error.as_ref(),
                        )
                        .child(div().child(
                            button("guided-use-serial", "Use serial number").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.use_typed_serial(window, cx)
                                }),
                            ),
                        )),
                    );
            }
            Some(serial) => {
                let routes = label_routes(&options);
                let local = routes.contains(&Route::Local);
                let p2p = routes.iter().find_map(|r| match r {
                    Route::P2p(adapter) if self.offers_p2p(*adapter) => Some(*adapter),
                    _ => None,
                });
                frame = frame
                    .child(
                        div()
                            .p(px(12.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .rounded(px(RADIUS_L))
                            .bg(rgb(colors().raised))
                            .border_1()
                            .border_color(hairline())
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .debug_selector(|| "guided-serial-masked".into())
                                            .font_family(MONO)
                                            .text_size(px(13.))
                                            .child(format!("SN {}", mask_serial(serial))),
                                    )
                                    .child(text_button("guided-serial-change", "Change").on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.clear_serial(window, cx)
                                        }),
                                    )),
                            )
                            .child(hint(
                                "Read from the label. Nothing is connected or sent until you pick \
                                 a way below and select Connect.",
                            ))
                            .when(g.code.is_some(), |d| {
                                d.child(hint(if p2p.is_some() {
                                    "The safety code on the label was read too. Only the P2P \
                                     connection uses it."
                                } else {
                                    "The safety code on the label was read too. It stays here \
                                     and isn't used on the local network."
                                }))
                            }),
                    )
                    .child(label("How to reach it"))
                    .when(local, |f| {
                        f.child(
                            route_row(
                                "guided-route-local",
                                "Find it on this network",
                                &scan_context(gateway_origin(self).as_deref()),
                                None,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.label_route(Route::Local, window, cx),
                            )),
                        )
                    })
                    .when_some(p2p, |f, adapter| {
                        f.child(
                            route_row(
                                "guided-route-p2p",
                                "Connect over P2P",
                                "Through the vendor's service, by serial number. Live view over \
                                 P2P isn't verified for every model",
                                Some("Experimental"),
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.label_route(Route::P2p(adapter), window, cx)
                                },
                            )),
                        )
                    })
                    .when_some(off_network_help(&options, gateway), |f, help| {
                        f.child(notice(NoticeKind::Info, "Device at another site?", help))
                    });
            }
        }
        frame
            .child(
                div().child(
                    text_button("guided-label-address", "Enter IP address instead").on_click(
                        cx.listener(|this, _, window, cx| this.label_to_address(window, cx)),
                    ),
                ),
            )
            .footer_left(self.back_button(cx))
            .footer_right(cancel_button(reading, cx))
    }

    pub(super) fn bulk_frame(
        &self,
        w: &DeviceWizard,
        bulk: &Bulk,
        cx: &mut Context<Self>,
    ) -> DialogFrame {
        let running = bulk.running.is_some();
        let counts = bulk.counts();
        let queued = bulk
            .items
            .iter()
            .filter(|i| i.outcome == ItemOutcome::Waiting || retries(&i.outcome))
            .count();
        let started = bulk
            .items
            .iter()
            .any(|i| !matches!(i.outcome, ItemOutcome::Waiting));
        let err = |field: Field| w.errors.get(&field);
        let rows = bulk
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let (color, state) = match &item.outcome {
                    ItemOutcome::Waiting => (colors().muted, "Waiting"),
                    ItemOutcome::Running => (colors().accent, "Connecting…"),
                    ItemOutcome::Saved => (colors().ok, "Saved"),
                    ItemOutcome::Duplicate => (colors().muted, "Already added"),
                    ItemOutcome::Failed { .. } => (colors().danger, "Failed"),
                };
                div()
                    .debug_selector(move || format!("guided-bulk-{i}"))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .border_1()
                    .border_color(hairline())
                    .rounded(px(RADIUS_L))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(dot(color))
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(MONO)
                                    .text_size(px(12.))
                                    .child(item.address.clone()),
                            )
                            .child(
                                hint(match &item.model {
                                    Some(model) => format!("{} · {model}", item.adapter.label()),
                                    None => item.adapter.label().to_string(),
                                })
                                .flex_1()
                                .clip_line(),
                            )
                            .child(meta(state).flex_none()),
                    )
                    .when_some(item.line.clone(), |d, line| {
                        d.child(div().text_size(px(12.)).child(line))
                    })
                    .when_some(item.help.clone(), |d, help| d.child(hint(help)))
                    .when_some(
                        bulk.latest.as_ref().filter(|(at, _)| *at == i),
                        |d, (_, image)| {
                            d.child(
                                img(ImageSource::Render(image.clone()))
                                    .w_full()
                                    .h(px(140.))
                                    .object_fit(ObjectFit::Contain),
                            )
                        },
                    )
                    .when_some(item.verified.as_ref().filter(|_| !running), |d, channel| {
                        d.child(
                            div().child(
                                button(
                                    SharedString::from(format!("guided-bulk-open-{i}")),
                                    format!("Open {}", channel.name),
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| this.show_imported(i, window, cx),
                                )),
                            ),
                        )
                    })
            })
            .collect::<Vec<_>>();
        let new_site = w.site_choice == Some(crate::device_rules::SiteChoice::New);
        let primary_button = if running {
            primary_busy("wizard-primary", "Importing…")
        } else if queued > 0 && self.secrets_ok {
            primary(
                "wizard-primary",
                if started {
                    format!("Try again ({queued})")
                } else {
                    format!("Import {queued} devices")
                },
            )
            .on_click(cx.listener(|this, _, window, cx| this.start_bulk(window, cx)))
        } else if queued > 0 {
            primary_disabled("wizard-primary", format!("Import {queued} devices"))
        } else {
            primary("wizard-primary", "Done")
                .on_click(cx.listener(|this, _, window, cx| this.close_dialog(window, cx)))
        };
        DialogFrame::new("Import devices")
            .width(560.)
            .steps(&GUIDED_STEPS, 2)
            .body_id(("wizard-body", 15usize))
            .when_some(self.secrets_notice(), |f, n| f.child(n))
            .child(
                div()
                    .debug_selector(|| "guided-bulk-summary".into())
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(import_line(counts)),
            )
            .when(!started, |f| {
                f.child(form_field("Username", &w.user, err(Field::User)))
                    .child(
                        form_field("Password", &w.pass, err(Field::Pass)).child(hint(
                            "Each device gets one try. A rejected login pauses the import.",
                        )),
                    )
                    .child(self.site_picker(w, true, cx))
                    .when(new_site, |f| {
                        f.child(form_field("Site name", &w.site_name, err(Field::SiteName)))
                            .child(form_field("Time zone", &w.site_tz, err(Field::SiteTz)))
                    })
            })
            .when(started && counts.failed > 0 && !running, |f| {
                f.child(
                    form_field("Password", &w.pass, err(Field::Pass))
                        .child(hint("Change it to try a device that refused it again.")),
                )
            })
            .when(!running && queued > 0, |f| {
                f.child(hint("The first camera on each device is checked before saving. To choose a different camera, add that recorder separately."))
                    .child(checkbox("guided-bulk-inventory", "Allow saving without a picture if video is unavailable", bulk.allow_unverified)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(bulk) = this.guided().and_then(|g| g.bulk.as_mut()) {
                                bulk.allow_unverified = !bulk.allow_unverified;
                                cx.notify();
                            }
                        })))
            })
            .child(div().flex().flex_col().gap(px(6.)).children(rows))
            .when_some(w.error.clone(), |f, (title, help)| {
                f.child(notice(NoticeKind::Error, title, help))
            })
            .when(!running && !started, |f| {
                f.footer_left(self.back_button(cx))
            })
            .when(running, |f| {
                f.footer_left(
                    button("guided-bulk-stop", "Stop after this device")
                        .on_click(cx.listener(|this, _, _, cx| this.stop_bulk(cx))),
                )
            })
            .footer_right(cancel_button(running, cx))
            .footer_right(primary_button)
    }

    /// The guided part of Connect: the brand and the local adapter, or what P2P means.
    pub(super) fn guided_connect_header(
        &self,
        w: &DeviceWizard,
        g: &Guided,
        cx: &mut Context<Self>,
    ) -> Div {
        let adapter = w.base.vendor;
        let column = div().flex().flex_col().gap(px(10.));
        if adapter.uses_p2p() {
            return column.child(notice(
                NoticeKind::Info,
                "P2P through the vendor's service · Experimental",
                "The device is reached by its serial number through the vendor's service, not \
                 on this network. Live view over P2P isn't verified for every model yet.",
            ));
        }
        let brand = g.brand.or_else(|| label_brand(adapter));
        let choose_brand = g.connect_from == Step::Method || g.connect_from == Step::Label;
        let column = column.when(choose_brand, |d| {
            d.child(label("Brand")).child(brand_chips(
                "guided-address-brand",
                brand,
                cx,
                |root, brand, window, cx| root.address_brand(brand, window, cx),
            ))
        });
        let Some(brand) = brand else {
            return column;
        };
        let options = self.app.connection_options(brand);
        let methods = local_methods(&options);
        let caption = methods
            .iter()
            .position(|m| *m == adapter)
            .map(|i| local_method_text(adapter, i == 0).1);
        column
            .child(label("Connection"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(methods.iter().enumerate().map(|(i, method)| {
                        let method = *method;
                        let key = format!("guided-method-{}", method.as_str());
                        chip(
                            SharedString::from(key.clone()),
                            local_method_text(method, i == 0).0,
                            method == adapter,
                        )
                        .debug_selector(move || key.clone())
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.choose_brand(method, window, cx),
                        ))
                    })),
            )
            .when_some(caption, |d, caption| d.child(hint(caption)))
            .when(brand == Vendor::Imou, |d| {
                d.child(hint(
                    "Imou cameras answer on the local network only through ONVIF or RTSP, on \
                     models that have them. Use the camera's own password.",
                ))
            })
            .when(crate::label_qr::reads_labels(brand), |d| {
                d.child(div().child(
                    text_button("guided-connect-label", "Only have the serial number?").on_click(
                        cx.listener(|this, _, window, cx| this.connect_to_label(window, cx)),
                    ),
                ))
            })
    }

    /// Stop for a running guided test, and the P2P stages.
    pub(super) fn guided_test_line(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> Option<Div> {
        let p2p = w.base.vendor.uses_p2p();
        let line = div().flex().items_center().gap(px(10.));
        match &w.test {
            TestState::Running { .. } => Some(
                line.child(if p2p {
                    hint("Reaching the vendor's P2P service, then signing in…").flex_1()
                } else {
                    div().flex_1()
                })
                .child(
                    text_button("guided-stop-test", "Stop")
                        .on_click(cx.listener(|this, _, _, cx| this.stop_test(cx))),
                ),
            ),
            TestState::Failed(failure) if p2p => {
                let failed = failed_stage(&failure.problem);
                Some(line.children(Stage::ALL.map(|stage| {
                    let before = (stage as usize) < (failed as usize);
                    let (color, text) = if before {
                        (colors().ok, format!("{} ✓", stage.label()))
                    } else if stage == failed {
                        (colors().danger, format!("{} ✗", stage.label()))
                    } else {
                        (colors().muted, format!("{} –", stage.label()))
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(dot(color))
                        .child(meta(text))
                })))
            }
            _ => None,
        }
    }

    /// Review's picture: the channel to check and open, one decoded frame or why there is
    /// none, and the consent to save without one.
    pub(super) fn picture_section(
        &self,
        w: &DeviceWizard,
        g: &Guided,
        tested: &Tested,
        cx: &mut Context<Self>,
    ) -> Div {
        let probe = &tested.probe;
        let vendor = tested.draft.vendor;
        let busy = w.saving.is_some();
        let mut channels: Vec<_> = probe.channels.iter().collect();
        channels.sort_by_key(|c| c.index);
        let selected = g.picture.channel;
        let name = selected
            .and_then(|i| channels.iter().find(|c| c.index == i))
            .map(|c| c.name.clone());
        let allowed = !probe.management_refused
            && preview_allowed(probe.rtsp)
            && !matches!(&g.picture.state, PictureState::Failed { problem, .. } if !preview_retry_allowed(problem));
        let forced_off = crate::device_rules::live_check_failed(probe.rtsp);
        let chips = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .children(channels.iter().map(|c| {
                let index = c.index;
                chip(
                    SharedString::from(format!("guided-channel-{index}")),
                    c.name.clone(),
                    selected == Some(index),
                )
                .when(allowed && !busy, |c| {
                    c.on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_picture_channel(index, window, cx)
                    }))
                })
            }));
        let surface = div()
            .debug_selector(|| "guided-picture".into())
            .w_full()
            .h(px(220.))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(VIDEO_BG))
            .text_size(px(12.))
            .text_color(rgb(VIDEO_MUTED));
        let surface = match &g.picture.state {
            PictureState::Shown(image) => surface.child(
                img(ImageSource::Render(image.clone()))
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
            PictureState::Loading => surface.child(format!(
                "Getting a picture from {}…",
                name.as_deref().unwrap_or("the camera")
            )),
            PictureState::Failed { .. } => surface.child("No picture"),
            PictureState::Idle if !allowed => {
                surface.child("No picture: video refused this account")
            }
            PictureState::Idle => surface.child("No picture checked yet"),
        };
        let shown = g.picture.shown();
        let status: Option<AnyElement> = match &g.picture.state {
            PictureState::Shown(_) => Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(dot(colors().ok))
                    .child(
                        div()
                            .debug_selector(|| "guided-picture-proof".into())
                            .text_size(px(12.))
                            .child(format!(
                                "{} · {}",
                                proof_label(vendor, self.app.remote().is_some()),
                                name.clone().unwrap_or_default()
                            )),
                    )
                    .into_any_element(),
            ),
            PictureState::Failed {
                problem,
                title,
                help,
            } => {
                let retry = preview_retry_allowed(problem) && !busy;
                let more = allowed && channels.len() > 1;
                let mut lines = vec![notice_text(help.clone()).into_any_element()];
                if more {
                    lines.push(
                        notice_text(format!(
                            "This device has {}. Pick another one above to check it.",
                            cameras_text(channels.len())
                        ))
                        .into_any_element(),
                    );
                }
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(notice_lines(NoticeKind::Warn, title.clone(), lines))
                        .when_some(selected.filter(|_| retry), |d, index| {
                            d.child(div().child(
                                button("guided-picture-retry", "Try again").on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.start_picture(index, window, cx)
                                    },
                                )),
                            ))
                        })
                        .into_any_element(),
                )
            }
            PictureState::Idle if !allowed => Some(
                notice(
                    NoticeKind::Warn,
                    "Video refused this account",
                    "The device accepted the sign-in but not for live video, so no picture is \
                     asked for: each try would count as a wrong password.",
                )
                .into_any_element(),
            ),
            PictureState::Idle => selected.filter(|_| !busy).map(|index| {
                div()
                    .child(
                        button("guided-picture-check", "Check picture").on_click(cx.listener(
                            move |this, _, window, cx| this.start_picture(index, window, cx),
                        )),
                    )
                    .into_any_element()
            }),
            PictureState::Loading => None,
        };
        let open_name = name.clone().unwrap_or_else(|| "the camera".into());
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(label(if channels.len() > 1 {
                "Channel to check and open"
            } else {
                "Picture"
            }))
            .when(channels.len() > 1, |d| d.child(chips))
            .child(surface)
            .children(status)
            .when(!shown, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            checkbox(
                                "guided-inventory",
                                "Save without a picture",
                                g.inventory_only,
                            )
                            .when(!busy, |c| {
                                c.on_click(
                                    cx.listener(|this, _, _, cx| this.toggle_inventory_only(cx)),
                                )
                            }),
                        )
                        .child(hint(format!(
                            "Video isn't proven yet: the device and its {} are saved without a \
                             picture, and none is shown as live.",
                            cameras_text(channels.len())
                        ))),
                )
            })
            .when(!channels.is_empty(), |d| {
                let closed = if forced_off {
                    Some("Live video didn't pass the check, so no camera opens on its own")
                } else if !shown {
                    Some("A camera opens on its own only once its picture showed")
                } else {
                    None
                };
                d.child(if let Some(why) = closed {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            checkbox(
                                "wizard-show",
                                format!("Open {open_name} after saving"),
                                false,
                            )
                            .opacity(0.5)
                            .cursor_default(),
                        )
                        .child(hint(why))
                } else {
                    div().child(
                        checkbox(
                            "wizard-show",
                            format!("Open {open_name} after saving"),
                            w.show_on_grid,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_show_on_grid(cx))),
                    )
                })
            })
    }

    /// The SmartPSS notice of an import that runs through the wizard, with Skip.
    pub(super) fn import_notice(&self, w: &DeviceWizard, cx: &mut Context<Self>) -> Option<Div> {
        let import = w.import.as_ref()?;
        let name = if import.name.is_empty() {
            "this device"
        } else {
            import.name.as_str()
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().child(notice(
                    NoticeKind::Info,
                    format!(
                        "SmartPSS device {} of {}: {name}",
                        import.index, import.total
                    ),
                    "SmartPSS keeps passwords to itself. Type this device's password.",
                )))
                .child(button("smartpss-skip", "Skip").on_click(
                    cx.listener(|this, _, window, cx| this.skip_smartpss_device(window, cx)),
                )),
        )
    }

    /// Lets go of what the guided wizard holds before it closes or steps back from Review:
    /// stops the picture check and discards the gateway's copy of a passed test that won't be
    /// saved.
    pub(crate) fn release_review(&mut self) {
        let Some(Dialog::Device(w)) = &mut self.dialog else {
            return;
        };
        let w = w.as_mut();
        if w.running() {
            w.test = TestState::Idle;
        }
        if let Some(g) = w.guided.as_deref_mut() {
            g.picture.reset(&mut self.rec.stale_thumbs);
            g.inventory_only = false;
            if let Some(bulk) = &mut g.bulk {
                bulk.cancelled.store(true, Ordering::Release);
                if let Some((_, image)) = bulk.latest.take() {
                    self.rec.stale_thumbs.push(image);
                }
            }
        }
        if w.mode == WizardMode::Add
            && w.saving.is_none()
            && let TestState::Passed(tested) = &w.test
        {
            self.app.discard_test(&tested.draft);
        }
    }

    /// The bulk import step's Enter.
    pub(super) fn confirm_guided(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self.wizard() else {
            return;
        };
        let step = w.step;
        let serial_focused = w
            .guided
            .as_ref()
            .is_some_and(|g| g.serial_input.focus_handle(cx).is_focused(window));
        match step {
            Step::Label if serial_focused => self.use_typed_serial(window, cx),
            Step::Find => self.continue_picked(window, cx),
            Step::Destinations => self.confirm_destinations(window, cx),
            Step::Bulk => self.start_bulk(window, cx),
            _ => {}
        }
    }
}

/// A route on the label step: title, what it means, and an optional tag.
fn route_row(
    id: &'static str,
    title: &'static str,
    caption: &str,
    tag: Option<&'static str>,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(RADIUS_L))
        .border_1()
        .border_color(hairline())
        .bg(rgb(colors().raised))
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgb(colors().selected))
                .border_color(rgb(colors().accent))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(heading(title))
                .child(hint(caption.to_string())),
        )
        .when_some(tag, |d, tag| {
            d.child(status_pill(tag, colors().warn, false))
        })
        .child(icon(crate::assets::ICON_CHEVRON_RIGHT).text_color(rgb(colors().muted)))
}

/// The second line of a found device: its model and brand, as far as it told.
fn found_line(found: &Discovered) -> String {
    match (&found.model, found.vendor) {
        (Some(model), Some(vendor)) => format!("{} · {model}", vendor.label()),
        (Some(model), None) => model.clone(),
        (None, Some(vendor)) => vendor.label().to_string(),
        (None, None) => "Brand not recognized".to_string(),
    }
}

/// Tests and saves one device of an import, off the UI thread. A test the import doesn't
/// save (stopped, or the save failed) is discarded.
fn import_one(
    app: &crate::backend::Backend,
    mut device: Device,
    credential: &DeviceCredential,
    new_site: Option<Site>,
    stop: &Arc<AtomicBool>,
    allow_unverified: bool,
) -> VmsResult<ItemResult> {
    if stop.load(Ordering::Relaxed) {
        return Ok(ItemResult::Stopped);
    }
    let probe = app.test_device(&device, Some(credential), None, None, stop.clone())?;
    let preview = first_channel(probe.channels.iter().map(|ch| ch.index))
        .ok_or_else(|| VmsError::Validation("No camera to preview.".into()))
        .and_then(|index| {
            app.preview_device(&device, Some(credential), &probe, index, stop)
                .map(|frame| (index, frame))
        });
    if stop.load(Ordering::Relaxed) {
        app.discard_test(&device);
        return Ok(ItemResult::Stopped);
    }
    let picture = match preview {
        Ok(picture) => Some(picture),
        Err(error)
            if allow_unverified
                && !probe.management_refused
                && (matches!(
                    error.device_problem(),
                    DeviceProblem::RtspTimeout
                        | DeviceProblem::RtspUnavailable
                        | DeviceProblem::StreamNotFound
                        | DeviceProblem::DeviceBusy
                        | DeviceProblem::UnsupportedAuth
                ) || matches!(error, VmsError::Media(_))) =>
        {
            None
        }
        Err(error) => {
            app.discard_test(&device);
            return Err(error);
        }
    };
    let tested = device.clone();
    let (name, _) = default_device_name(
        probe.name.as_deref(),
        probe.serial.as_deref(),
        probe.model.as_deref(),
        device.vendor,
        &device.host,
    );
    device.name = name;
    match app.add_device(
        new_site.as_ref(),
        &mut device,
        Some(credential),
        &probe,
        picture.is_none(),
    ) {
        Ok(channels) => Ok(ItemResult::Saved(Box::new(BulkSave {
            device,
            channels,
            warnings: probe.warnings,
            picture,
        }))),
        Err(e) => {
            app.discard_test(&tested);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, AtomicBool, Device, DeviceCredential, ItemResult, Ordering, Site, Vendor, import_one,
    };
    use vms_application::AppService;
    use vms_security::MemorySecretStore;
    use vms_simulator::isapi::{IsapiConfig, IsapiServer};
    use vms_simulator::{SimConfig, SimServer};
    use vms_storage::Database;

    #[test]
    fn easy_connect_bulk_saves_only_after_a_frame_or_consent()
    -> Result<(), Box<dyn std::error::Error>> {
        vms_media::init()?;
        let service = Arc::new(AppService::new(
            Database::open_in_memory()?,
            Arc::new(MemorySecretStore::persistent_for_tests()),
        ));
        service.bootstrap_admin("owner", "Owner", "Local-lab-123")?;
        service.login("owner", "Local-lab-123")?;
        let site = Site::new("Lab", "UTC")?;
        service.save_site(&site)?;
        let app = crate::backend::Backend::Local(service.clone());
        let video = SimServer::start(&SimConfig {
            port: 0,
            cameras: 2,
            width: 320,
            height: 240,
            ..Default::default()
        })?;
        let recorder = IsapiServer::start(IsapiConfig {
            port: 0,
            cameras: 2,
            username: "viewer".into(),
            password: "fixture".into(),
        })?;
        let mut draft = Device::new(site.id.clone(), "Gate", Vendor::Hikvision, "127.0.0.1");
        draft.http_port = recorder.port;
        draft.rtsp_port = video.port;
        let stop = Arc::new(AtomicBool::new(true));
        let login = DeviceCredential::new("viewer", "fixture");
        assert!(matches!(
            import_one(&app, draft.clone(), &login, None, &stop, false)?,
            ItemResult::Stopped
        ));
        assert_eq!(recorder.credentialed_requests(), 0);
        stop.store(false, Ordering::Release);
        let wrong = DeviceCredential::new("viewer", "wrong");
        assert!(import_one(&app, draft.clone(), &wrong, None, &stop, true).is_err());
        assert_eq!(recorder.credentialed_requests(), 1);
        let unused = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        draft.rtsp_port = unused;
        assert!(import_one(&app, draft.clone(), &login, None, &stop, false).is_err());
        assert!(service.devices(None)?.is_empty());
        let ItemResult::Saved(inventory) =
            import_one(&app, draft.clone(), &login, None, &stop, true)?
        else {
            panic!("consented inventory should be saved");
        };
        assert!(inventory.picture.is_none());
        assert_eq!(inventory.channels.len(), 2);
        service.delete_device(&inventory.device.id)?;
        draft.rtsp_port = video.port;
        let ItemResult::Saved(saved) = import_one(&app, draft, &login, None, &stop, false)? else {
            panic!("expected the verified recorder");
        };
        let (channel, frame) = saved.picture.expect("verified import needs a picture");
        assert_eq!(channel, 1);
        assert!(crate::tile::to_render_image(&frame).is_some());
        assert_eq!(saved.channels.len(), 2);
        assert_eq!(service.devices(None)?.len(), 1);
        Ok(())
    }
}
