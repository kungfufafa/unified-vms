//! "Add shop" (docs/SITE_LINK.md): the owner names a shop and gets a one-time code, shown
//! as text and as a QR. The QR carries an invite, the hub's agent address and fingerprint
//! with the code, when the console has both. Once the shop's helper pairs with it, the shop
//! joins the fleet and is saved, and its cameras appear.

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::*;
use qrcode::{Color, QrCode};
use vms_sitelink::{Code, Invite, LinkState};

use crate::dialog::{Dialog, DialogFrame};
use crate::problem_text::message;
use crate::root::{Root, input};
use crate::site_fleet::Shop;
use crate::text_input::{Edited, TextInput};
use crate::theme::*;

pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);
pub const POLL: Duration = Duration::from_secs(2);
/// A QR module's side in pixels, and the quiet zone around the symbol in modules.
const MODULE: f32 = 6.;
const QUIET: usize = 4;

pub struct AddShop {
    pub name: Entity<TextInput>,
    pub stage: Stage,
    pub problem: Option<Problem>,
    _edit: Subscription,
}

pub enum Stage {
    /// The shop's name is asked for, while task `minting` asks the hub for a code.
    Naming { minting: Option<u64> },
    /// The code is shown while its task waits for the shop to pair.
    Pairing(Pairing),
}

pub struct Pairing {
    pub shop: Shop,
    pub code: Code,
    /// What the shop scans to pair over TLS, when the fleet has its hub's pin and agent
    /// address. Without it the QR carries the code alone.
    pub invite: Option<Invite>,
    pub expires: Instant,
    pub task: u64,
    /// The shop paired, and the task joins and saves it.
    pub adding: bool,
}

pub enum Problem {
    NoCode(SharedString),
    Expired,
    NotAdded(SharedString),
}

impl AddShop {
    pub fn adding(&self) -> bool {
        matches!(&self.stage, Stage::Pairing(pairing) if pairing.adding)
    }

    pub fn focus_order(&self, cx: &App) -> Vec<FocusHandle> {
        match self.stage {
            Stage::Naming { .. } => vec![self.name.focus_handle(cx)],
            Stage::Pairing(_) => Vec::new(),
        }
    }

    fn name(&self, cx: &App) -> String {
        self.name.read(cx).text().trim().to_string()
    }

    fn naming(&self, task: u64) -> bool {
        matches!(self.stage, Stage::Naming { minting: Some(t) } if t == task)
    }

    fn pairing(&mut self, task: u64) -> Option<&mut Pairing> {
        match &mut self.stage {
            Stage::Pairing(pairing) if pairing.task == task => Some(pairing),
            _ => None,
        }
    }

    fn fail(&mut self, problem: Problem) {
        self.stage = Stage::Naming { minting: None };
        self.problem = Some(problem);
    }
}

impl Pairing {
    /// What the QR encodes.
    pub fn scan(&self) -> String {
        self.invite
            .as_ref()
            .map_or_else(|| self.code.to_string(), Invite::encode)
    }
}

impl Root {
    pub fn open_add_shop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.fleet().is_none() {
            return;
        }
        let name = input(cx, "e.g. Toko Sudirman", false, "");
        let edit = cx.subscribe(&name, |root, _, _: &Edited, cx| {
            if let Some(d) = root.add_shop_dialog() {
                d.problem = None;
                cx.notify();
            }
        });
        let dialog = AddShop {
            name,
            stage: Stage::Naming { minting: None },
            problem: None,
            _edit: edit,
        };
        self.open_dialog(Dialog::AddShop(Box::new(dialog)), window, cx);
    }

    fn add_shop_dialog(&mut self) -> Option<&mut AddShop> {
        match &mut self.dialog {
            Some(Dialog::AddShop(d)) => Some(d),
            _ => None,
        }
    }

    /// Asks the hub for a code for the named shop, waits until the shop pairs with it or
    /// it expires, then joins and saves the shop. Closing the dialog ends the wait.
    pub fn get_shop_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fleet) = self.app.fleet().cloned() else {
            return;
        };
        let Some(Dialog::AddShop(d)) = &self.dialog else {
            return;
        };
        let name = d.name(cx);
        if name.is_empty() || !matches!(d.stage, Stage::Naming { minting: None }) {
            return;
        }
        let task = self.next_gen();
        if let Some(d) = self.add_shop_dialog() {
            d.stage = Stage::Naming {
                minting: Some(task),
            };
            d.problem = None;
        }
        let dir = self.data_dir.clone();
        cx.spawn_in(window, async move |this, cx| {
            let expires = cx.background_executor().now() + CODE_TTL;
            let minting = fleet.clone();
            let minted = cx
                .background_executor()
                .spawn(async move { minting.mint(CODE_TTL) })
                .await;
            let shown = this.update_in(cx, |root, window, cx| {
                let d = root.add_shop_dialog().filter(|d| d.naming(task))?;
                match minted {
                    Ok((site, code)) => {
                        let shop = Shop { site, name };
                        d.stage = Stage::Pairing(Pairing {
                            shop,
                            invite: fleet.invite(&code),
                            code,
                            expires,
                            task,
                            adding: false,
                        });
                    }
                    Err(error) => d.fail(Problem::NoCode(message(&error).into())),
                }
                root.refocus_dialog(window, cx);
                cx.notify();
                Some(root.add_shop_dialog()?.pairing(task)?.shop.site.clone())
            });
            let Ok(Some(site)) = shown else { return };
            loop {
                cx.background_executor().timer(POLL).await;
                let now = cx.background_executor().now();
                let waiting = this.update_in(cx, |root, window, cx| {
                    let d = root.add_shop_dialog()?;
                    if now < d.pairing(task)?.expires {
                        return Some(());
                    }
                    d.fail(Problem::Expired);
                    root.refocus_dialog(window, cx);
                    cx.notify();
                    None
                });
                if !matches!(waiting, Ok(Some(()))) {
                    return;
                }
                let (fleet, site) = (fleet.clone(), site.clone());
                let state = cx
                    .background_executor()
                    .spawn(async move { fleet.status(&site) })
                    .await;
                if matches!(state, Ok(LinkState::Online)) {
                    break;
                }
            }
            let adding = this.update_in(cx, |root, _, cx| {
                let pairing = root.add_shop_dialog()?.pairing(task)?;
                pairing.adding = true;
                cx.notify();
                Some(pairing.shop.clone())
            });
            let Ok(Some(shop)) = adding else { return };
            let name = shop.name.clone();
            let added = cx
                .background_executor()
                .spawn(async move { crate::site_link_config::add_shop(&fleet, shop, &dir) })
                .await;
            let _ = this.update_in(cx, |root, window, cx| {
                let Some(d) = root.add_shop_dialog() else {
                    return;
                };
                if d.pairing(task).is_none() {
                    return;
                }
                match added {
                    Ok(()) => {
                        root.close_dialog(window, cx);
                        root.reload();
                        root.set_status(format!("Added {name}"), false);
                    }
                    Err(error) => {
                        d.fail(Problem::NotAdded(message(&error).into()));
                        root.refocus_dialog(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn add_shop_frame(&self, d: &AddShop, cx: &mut Context<Self>) -> DialogFrame {
        let cancel = button("shop-cancel", "Cancel")
            .when(d.adding(), |b| b.opacity(0.5).cursor_default())
            .when(!d.adding(), |b| {
                b.on_click(cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)))
            });
        let frame = DialogFrame::new("Add shop").footer_right(cancel);
        match &d.stage {
            Stage::Naming { minting } => {
                let action = match minting {
                    Some(_) => primary_busy("shop-get-code", "Getting a code…"),
                    None if d.name(cx).is_empty() => primary_disabled("shop-get-code", "Get code"),
                    None => primary("shop-get-code", "Get code").on_click(
                        cx.listener(|this, _, window, cx| this.get_shop_code(window, cx)),
                    ),
                };
                frame
                    .child(field("Shop name", d.name.clone()))
                    .when_some(d.problem.as_ref(), |f, problem| {
                        f.child(match problem {
                            Problem::NoCode(error) => {
                                notice(NoticeKind::Error, "Couldn't get a code", error.clone())
                            }
                            Problem::Expired => notice(
                                NoticeKind::Warn,
                                "The code expired",
                                "The shop didn't connect in time. Get a new code to try again.",
                            ),
                            Problem::NotAdded(error) => {
                                notice(NoticeKind::Error, "Couldn't add the shop", error.clone())
                            }
                        })
                    })
                    .footer_right(action)
            }
            Stage::Pairing(pairing) => frame
                .width(480.)
                .child(div().text_color(rgb(colors().text_2)).child(format!(
                    "At {}, open the Site Link helper and {}. The code works once, within {} minutes.",
                    pairing.shop.name,
                    match pairing.invite {
                        Some(_) => "scan this. The scan carries your hub's address and its fingerprint with the code",
                        None => "enter this code or scan it",
                    },
                    CODE_TTL.as_secs() / 60
                )))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(24.))
                        .children(qr(&pairing.scan()))
                        .child(
                            div()
                                .debug_selector(|| "shop-code".into())
                                .font_family(MONO)
                                .text_size(px(28.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors().text))
                                .child(pairing.code.to_string()),
                        ),
                )
                .map(|f| {
                    if pairing.adding {
                        f.footer_right(primary_busy("shop-adding", "Adding the shop…"))
                    } else {
                        f.child(hint(format!(
                            "Waiting for {} to connect…",
                            pairing.shop.name
                        )))
                    }
                }),
        }
    }
}

/// `text` as a QR: black modules on white inside a quiet zone, each a square of whole pixels.
fn qr(text: &str) -> Option<Div> {
    let symbol = QrCode::new(text).ok()?;
    let width = symbol.width();
    let dark: Vec<(usize, usize)> = symbol
        .to_colors()
        .into_iter()
        .enumerate()
        .filter(|(_, color)| *color == Color::Dark)
        .map(|(i, _)| (i % width + QUIET, i / width + QUIET))
        .collect();
    let side = (width + 2 * QUIET) as f32 * MODULE;
    Some(
        div()
            .debug_selector(|| "shop-qr".into())
            .flex_none()
            .size(px(side))
            .bg(rgb(0xffffff))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let origin = point(bounds.origin.x.round(), bounds.origin.y.round());
                        for (x, y) in dark {
                            let at = point(px(x as f32 * MODULE), px(y as f32 * MODULE));
                            window.paint_quad(fill(
                                Bounds::new(origin + at, size(px(MODULE), px(MODULE))),
                                rgb(0x000000),
                            ));
                        }
                    },
                )
                .size_full(),
            ),
    )
}
