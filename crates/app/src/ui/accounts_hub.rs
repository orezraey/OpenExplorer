use super::*;

// ---------------------------------------------------------------------------------------------
// Central de Contas

pub(crate) enum HubQuota {
    Known { total: u64, free: u64, used_frac: f32, help: String },
    UnlimitedUsed { used: u64, help: String },
    Loading,
    Info(String),
}

pub(crate) struct HubCard {
    pub key: String,
    pub provider: crate::servers::Provider,
    pub icon: &'static Icon,
    pub drive_name: String,
    pub user_name: Option<String>,
    pub email_or_addr: String,
    pub quota: HubQuota,
    pub open_loc: Location,
    pub in_pane: [bool; layout::MAX_PANES],
    pub edit_id: Option<String>,
    pub remove_target: actions::AccountTarget,
}

impl HubCard {
    pub(crate) fn matches_search(&self, q: &str) -> bool {
        let q = q.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        q.split_whitespace().all(|w| {
            self.drive_name.to_lowercase().contains(w)
                || self.provider.label().to_lowercase().contains(w)
                || self.user_name.as_deref().is_some_and(|u| u.to_lowercase().contains(w))
                || self.email_or_addr.to_lowercase().contains(w)
        })
    }
}

/// An account's storage as Google reported it, for its card in Contas, its bar in the tree and
/// its tile in Este Computador.
pub(crate) fn drive_quota(s: &State, email: &str) -> HubQuota {
    match s.quotas.get(email) {
        Some(Some(q)) => match (q.limit.filter(|&l| l > 0), q.free()) {
            (Some(total), Some(free)) => HubQuota::Known {
                total,
                free,
                used_frac: (q.usage as f64 / total as f64).clamp(0.0, 1.0) as f32,
                help: quota_help(*q),
            },
            _ => HubQuota::UnlimitedUsed { used: q.usage, help: quota_help(*q) },
        },
        Some(None) | None => HubQuota::Loading,
    }
}

/// A server account's storage as its service reported it, or what stands for it where there is
/// no quota (B2 pays as it goes, Telegram has no limit, a server shows its address).
pub(crate) fn server_quota(s: &State, sv: &openexplorer_remote::Server) -> HubQuota {
    use crate::servers::Provider;
    match Provider::of_server(sv) {
        Provider::OneDrive => match s.servers.onedrive.quotas.get(&sv.id) {
            Some(Some(q)) if q.total > 0 => HubQuota::Known {
                total: q.total,
                free: q.remaining,
                used_frac: (q.used as f64 / q.total as f64).clamp(0.0, 1.0) as f32,
                help: tr!("common.used_size_of_whole_size", size = format_size(q.used), whole_size = whole_size(q.total)),
            },
            Some(Some(q)) => HubQuota::UnlimitedUsed {
                used: q.used,
                help: tr!("ui.used_size", size = format_size(q.used)),
            },
            Some(None) | None => HubQuota::Loading,
        },
        Provider::Dropbox => match s.servers.dropbox_quotas.get(&sv.id) {
            Some(Some(q)) if q.total > 0 => {
                let free = q.total.saturating_sub(q.used);
                HubQuota::Known {
                    total: q.total,
                    free,
                    used_frac: (q.used as f64 / q.total as f64).clamp(0.0, 1.0) as f32,
                    help: tr!("common.used_size_of_whole_size", size = format_size(q.used), whole_size = whole_size(q.total)),
                }
            }
            Some(Some(q)) => HubQuota::UnlimitedUsed {
                used: q.used,
                help: tr!("ui.used_size", size = format_size(q.used)),
            },
            Some(None) | None => HubQuota::Loading,
        },
        Provider::Box => match s.servers.box_quotas.get(&sv.id) {
            Some(Some(q)) => match q.total.filter(|&t| t > 0) {
                Some(total) => HubQuota::Known {
                    total,
                    free: total.saturating_sub(q.used),
                    used_frac: (q.used as f64 / total as f64).clamp(0.0, 1.0) as f32,
                    help: tr!("common.used_size_of_whole_size", size = format_size(q.used), whole_size = whole_size(total)),
                },
                None => HubQuota::UnlimitedUsed {
                    used: q.used,
                    help: tr!("ui.used_size", size = format_size(q.used)),
                },
            },
            Some(None) | None => HubQuota::Loading,
        },
        Provider::Mega => match s.servers.mega_quotas.get(&sv.id) {
            Some(Some(q)) if q.total > 0 => {
                let free = q.total.saturating_sub(q.used);
                HubQuota::Known {
                    total: q.total,
                    free,
                    used_frac: (q.used as f64 / q.total as f64).clamp(0.0, 1.0) as f32,
                    help: crate::mega::quota_help(*q),
                }
            }
            Some(Some(q)) => HubQuota::UnlimitedUsed {
                used: q.used,
                help: crate::mega::quota_help(*q),
            },
            Some(None) | None => HubQuota::Loading,
        },
        Provider::B2 => HubQuota::Info(t!("ui.pay_as_you_go_storage").into()),
        Provider::S3 => HubQuota::Info(t!("ui.pay_as_you_go_storage").into()),
        Provider::Telegram => HubQuota::Info(t!("ui.unlimited_storage_private_channel").into()),
        Provider::Seafile => match s.servers.seafile_quotas.get(&sv.id) {
            Some(Some(q)) => match q.limit() {
                Some(total) => {
                    let free = total.saturating_sub(q.usage);
                    HubQuota::Known {
                        total,
                        free,
                        used_frac: (q.usage as f64 / total as f64).clamp(0.0, 1.0) as f32,
                        help: tr!("common.used_size_of_whole_size", size = format_size(q.usage), whole_size = whole_size(total)),
                    }
                }
                None => HubQuota::UnlimitedUsed {
                    used: q.usage,
                    help: tr!("ui.used_size", size = format_size(q.usage)),
                },
            },
            Some(None) | None => HubQuota::Loading,
        },
        Provider::Nextcloud | Provider::OwnCloud | Provider::Sftp | Provider::Smb | Provider::Ftp | Provider::WebDav | Provider::GoogleDrive | Provider::Service(_) => HubQuota::Info(sv.address()),
    }
}

pub(crate) fn hub_cards(s: &State) -> Vec<HubCard> {
    use crate::servers::Provider;
    use openexplorer_remote::Protocol;

    let mut out = Vec::with_capacity(s.accounts.len() + s.servers.list.len());

    // 1. Google Drive accounts
    for a in &s.accounts {
        let user_name = (!a.name.trim().is_empty() && !a.name.eq_ignore_ascii_case(&a.email)).then(|| a.name.clone());
        let quota = drive_quota(s, &a.email);
        let in_pane = |p: usize| matches!(&s.panes[p].loc, Location::Drive { email, .. } if email == &a.email);
        out.push(HubCard {
            key: format!("gdrive:{}", a.email),
            provider: Provider::GoogleDrive,
            icon: &icons::PROVIDER_GDRIVE,
            drive_name: "GoogleDrive".into(),
            user_name,
            email_or_addr: a.email.clone(),
            quota,
            open_loc: Location::drive(&a.email, Space::MyDrive),
            in_pane: std::array::from_fn(&in_pane),
            edit_id: None,
            remove_target: actions::AccountTarget::GoogleDrive(a.email.clone()),
        });
    }

    // 2. Cloud accounts & remote servers in `s.servers.list`
    // Encrypted folders show inside the folder that holds each, not as accounts.
    for sv in s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)) {
        let provider = Provider::of_server(sv);
        let in_pane = |p: usize| matches!(&s.panes[p].loc, Location::Server { server, .. } if server.id == sv.id);

        let (drive_name, user_name, email_or_addr, open_loc, edit_id) = match provider {
            Provider::OneDrive => {
                let meta = s.servers.onedrive.accounts.iter().find(|a| a.id == sv.user);
                let business = meta.is_some_and(|m| m.business);
                let email = meta.map(|m| m.email.clone()).unwrap_or_else(|| sv.name.clone());
                let user_name = meta
                    .map(|m| m.name.trim())
                    .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&email))
                    .map(str::to_string);
                let drive_name = if business { "OneDrive For Business" } else { "OneDrive" }.to_string();
                (drive_name, user_name, email, crate::onedrive::files(sv), None)
            }
            Provider::Dropbox => {
                let meta = s.servers.dropbox_accounts.iter().find(|a| a.email.eq_ignore_ascii_case(&sv.user));
                let user_name = meta
                    .map(|m| m.name.trim())
                    .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&sv.user))
                    .map(str::to_string);
                ("Dropbox".into(), user_name, sv.user.clone(), crate::dropbox::top(sv), None)
            }
            Provider::Box => {
                let meta = s.servers.box_accounts.iter().find(|a| a.email.eq_ignore_ascii_case(&sv.user));
                let user_name = meta
                    .map(|m| m.name.trim())
                    .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&sv.user))
                    .map(str::to_string);
                ("Box".into(), user_name, sv.user.clone(), crate::box_cloud::files(sv), None)
            }
            Provider::Mega => ("Mega".into(), None, sv.user.clone(), crate::mega::cloud(sv), None),
            Provider::B2 => {
                let user_name = (!sv.name.trim().is_empty() && !sv.name.eq_ignore_ascii_case("Backblaze B2") && sv.name != sv.user).then(|| sv.name.clone());
                ("Backblaze B2".into(), user_name, sv.user.clone(), crate::b2::top(sv), None)
            }
            Provider::Telegram => {
                let user_name = (!sv.name.trim().is_empty() && sv.name != sv.user).then(|| sv.name.clone());
                ("Telegram".into(), user_name, format!("ID {}", sv.user), crate::servers::folder(sv, Vec::new()), None)
            }
            Provider::S3 => {
                let meta = s.servers.s3_accounts.iter().find(|a| a.id == sv.user);
                let label = meta.map_or("S3", |a| a.preset.label()).to_string();
                let addr = meta.map_or_else(|| sv.host.clone(), |a| a.endpoint.clone());
                let user_name = (!sv.name.trim().is_empty() && sv.name != label && sv.name != addr).then(|| sv.name.clone());
                (label, user_name, addr, crate::s3::top(sv), None)
            }
            Provider::Seafile => ("Seafile".into(), None, sv.name.clone(), crate::seafile::top(sv), None),
            Provider::Nextcloud | Provider::OwnCloud | Provider::Sftp | Provider::Smb | Provider::Ftp | Provider::WebDav | Provider::GoogleDrive | Provider::Service(_) => {
                let drive_name = match (provider, sv.protocol) {
                    (Provider::Ftp, Protocol::Ftps) => "FTPS",
                    (Provider::WebDav, Protocol::Dav) => "WebDAV (HTTP)",
                    _ => provider.label(),
                }
                .to_string();
                let user_or_addr = if !sv.user.is_empty() {
                    format!("{}@{}", sv.user, sv.host)
                } else {
                    sv.host.clone()
                };
                let user_name = (!sv.name.trim().is_empty()
                    && !sv.name.eq_ignore_ascii_case(&drive_name)
                    && !sv.name.eq_ignore_ascii_case(&sv.host)
                    && !sv.name.eq_ignore_ascii_case(&user_or_addr))
                .then(|| sv.name.clone());
                (drive_name, user_name, user_or_addr, crate::servers::folder(sv, Vec::new()), Some(sv.id.clone()))
            }
        };
        out.push(HubCard {
            key: format!("srv:{}", sv.id),
            provider,
            icon: Provider::server_icon(sv),
            drive_name,
            user_name,
            email_or_addr,
            quota: server_quota(s, sv),
            open_loc,
            in_pane: std::array::from_fn(&in_pane),
            edit_id,
            remove_target: actions::AccountTarget::Server(sv.id.clone()),
        });
    }

    out
}

pub(super) fn accounts_hub(s: &State, k: &Kit) -> El {
    use crate::servers::Provider;

    let all_cards = hub_cards(s);
    let active_filter = s.accounts_filter.filter(|&p| all_cards.iter().any(|c| c.provider == p));
    let search_query = s.accounts_search.text.as_str();

    // Left: "Todos" and each kind of account connected, listed as Opções lists its sections.
    let mut sidebar = col()
        .key("accounts-sidebar")
        .w(220.0)
        .h_full()
        .px(6.0)
        .pt(10.0)
        .pb(8.0)
        .gap(2.0)
        .fill(opt_nav_fill(k))
        .border_sides([0.0, 1.0, 0.0, 0.0], opt_line(k));

    let sidebar_row = |key: String, label: &str, glyph: El, count: usize, on: bool, pick: Option<Provider>| -> El {
        let mut r = opt_nav_row(k, key, label, Some(glyph), on, true)
            .role("tab")
            .label(label.to_string())
            .checked(on)
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus);
        if count > 0 {
            r = r.child(text(count.to_string()).font(k.ty.caption()).color(k.c.text_muted));
        }
        r.on_press(move |s: &mut State| {
            s.accounts_filter = pick;
        })
    };

    let all_on = active_filter.is_none();
    let globe_icon = icon(&icons::GLOBE, 16.0).color(k.c.icon_muted);
    sidebar = sidebar.child(sidebar_row("hub-filter-all".into(), t!("common.filter_all"), globe_icon, all_cards.len(), all_on, None));

    for provider in Provider::all() {
        let count = all_cards.iter().filter(|c| c.provider == provider).count();
        if count == 0 {
            continue;
        }
        let on = active_filter == Some(provider);
        let label = match provider {
            Provider::GoogleDrive => "GoogleDrive",
            _ => provider.label(),
        };
        sidebar = sidebar.child(sidebar_row(
            format!("hub-filter-{provider:?}"),
            label,
            icon(provider.icon(), 16.0),
            count,
            on,
            Some(provider),
        ));
    }

    // Over the list: what it shows, then the search and Adicionar conta on the right.
    let add_btn = Button::new(t!("ui.add_account"))
        .icon(&icons::PERSON_PLUS)
        .variant(ButtonVariant::Submit)
        .on_press(crate::servers::ask_add)
        .build(k)
        .cursor(Cursor::Pointer)
        .key("hub-add-account");

    let search_trailing: El = if !s.accounts_search.text.is_empty() {
        row()
            .key("hub-search-clear")
            .role("button")
            .label(t!("ui.clear_search"))
            .preserve_focus_on_press(true)
            .size(20.0, 20.0)
            .center()
            .radius(k.radius.sm)
            .hover(k.c.hover)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State| {
                s.accounts_search = rune::TextEdit::new("");
                s.accounts_search.focused = true;
            })
            .child(icon(k.glyph.close, 12.0).color(k.c.icon_muted))
    } else {
        el()
    };

    // The search field drawn as Opções' is.
    let search_box = row()
        .key("hub-search")
        .w(240.0)
        .h(30.0)
        .pl(2.0)
        .pr(6.0)
        .center_y()
        .radius(k.radius.md)
        .fill(rune::oklch(if k.dark { 0.2002 } else { 0.9491 }, 0.0, 0.0))
        .border(1.0, rune::oklch(if k.dark { 0.2645 } else { 0.8234 }, 0.0, 0.0))
        .child(
            rune_kit::TextInput::new(&s.accounts_search)
                .plain()
                .width(None)
                .height(28.0)
                .leading_icon(&icons::SEARCH)
                .label(t!("ui.search_accounts"))
                .placeholder(t!("ui.search_accounts"))
                .on_edit(|s: &mut State| &mut s.accounts_search)
                .build(k),
        )
        .child(if s.accounts_search.text.is_empty() { el() } else { search_trailing });

    let waiting_oauth = s.login.is_some() || s.servers.onedrive.login.is_some() || s.servers.dropbox_login.is_some() || s.servers.box_login.is_some();
    let title = match active_filter {
        None => t!("common.accounts"),
        Some(Provider::GoogleDrive) => "GoogleDrive",
        Some(p) => p.label(),
    };
    let mut top_bar = row().key("accounts-topbar").w_full().gap(10.0).center_y().child(opt_title(k, title)).child(el().grow(1.0));

    let waiting = waiting_oauth.then(|| {
            row()
                .key("hub-oauth-waiting")
                .h(28.0)
                .px(10.0)
                .gap(7.0)
                .center_y()
                .radius(14.0)
                .fill(k.alpha(k.c.text_accent, if k.dark { 0.16 } else { 0.09 }))
                .child(el().size(6.5, 6.5).radius(3.5).fill(k.c.text_accent))
                .child(text(t!("ui.waiting_for_authorization_in_the")).font(k.ty.caption()).color(k.c.text_accent))
    });
    if let Some(waiting) = waiting {
        top_bar = top_bar.child(waiting);
    }
    let top_bar = top_bar.child(search_box).child(add_btn);

    let visible: Vec<&HubCard> = all_cards
        .iter()
        .filter(|c| active_filter.is_none_or(|p| c.provider == p) && c.matches_search(search_query))
        .collect();


    let list_content: El = if all_cards.is_empty() {
        opt_surface(k, col().key("hub-empty").w_full().max_w(540.0).mt(8.0).padding(28.0).gap(10.0).items_start())
            .child(icon(&icons::CLOUD, 32.0))
            .child(text(t!("ui.no_accounts_connected_yet")).font(k.ty.body_medium).color(k.c.text_base))
            .child(
                text(t!("ui.click_add_account_above_to"))
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .min_w(0.0),
            )
    } else if visible.is_empty() {
        opt_surface(k, col().key("hub-no-match").w_full().max_w(520.0).padding(22.0).gap(10.0).items_start())
            .child(text(t!("ui.no_accounts_match_your_search")).font(k.ty.text_small_medium).color(k.c.text_base))
            .child(
                Button::new(t!("ui.clear_filters"))
                    .variant(ButtonVariant::Neutral)
                    .on_press(|s: &mut State| {
                        s.accounts_filter = None;
                        s.accounts_search = rune::TextEdit::new("");
                    })
                    .build(k).cursor(Cursor::Pointer),
            )
    } else {
        let mut cards = opt_card(k, "hub-cards");
        for (i, c) in visible.into_iter().enumerate() {
            if i > 0 {
                cards = cards.child(opt_divider(k));
            }
            // Identity line: bold Drive name + optional display name + muted email/host.
            let mut head = row()
                .w_full()
                .gap(10.0)
                .center_y()
                .min_w(0.0)
                .child(text(c.drive_name.clone()).font(k.ty.text_small_medium).color(k.c.text_base));

            if let Some(u) = &c.user_name {
                head = head.child(text(u.clone()).font(k.ty.text_small).color(k.c.text_base).truncate().shrink().min_w(0.0));
            }
            if !c.email_or_addr.is_empty() {
                head = head.child(
                    text(c.email_or_addr.clone())
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .truncate()
                        .shrink()
                        .min_w(0.0)
                        .help_when_truncated(c.email_or_addr.clone()),
                );
            }

            // Storage / quota line: "Tamanho 15 GB  Livre 12,1 GB  [━━━━░░░░]"
            let track_bg = k.alpha(k.c.text_base, if k.dark { 0.14 } else { 0.10 });
            let quota_row: El = match &c.quota {
                HubQuota::Known { total, free, used_frac, help } => {
                    let bar_w = 132.0;
                    let fill_w = if *used_frac > 0.0 { (bar_w * *used_frac).max(3.0) } else { 0.0 };
                    let fill_color = if *used_frac >= 0.90 {
                        k.c.danger.fg
                    } else if *used_frac >= 0.78 {
                        k.c.warning.fg
                    } else {
                        k.c.text_accent
                    };
                    let bar = row()
                        .w(bar_w)
                        .h(5.5)
                        .radius(3.0)
                        .fill(track_bg)
                        .clip_soft(3.0)
                        .child(el().w(fill_w).h_full().radius(3.0).fill(fill_color));
                    row()
                        .gap(8.0)
                        .center_y()
                        .help(help.clone())
                        .child(text(tr!("ui.whole_size_size_free", whole_size = whole_size(*total), size = format_size(*free))).font(k.ty.text_xsmall).color(k.c.text_muted))
                        .child(bar.ml(2.0))
                }
                HubQuota::UnlimitedUsed { used, help } => row()
                    .gap(8.0)
                    .center_y()
                    .help(help.clone())
                    .child(text(t!("ui.used")).font(k.ty.text_xsmall).color(k.c.text_muted))
                    .child(text(format_size(*used)).font(k.ty.text_xsmall_medium).color(k.c.text_base))
                    .child(text("·").font(k.ty.text_xsmall).color(k.c.text_faint))
                    .child(text(t!("ui.unlimited")).font(k.ty.text_xsmall).color(k.c.text_muted)),
                HubQuota::Loading => row()
                    .gap(8.0)
                    .center_y()
                    .child(text(t!("ui.size")).font(k.ty.text_xsmall).color(k.c.text_muted))
                    .child(text("—").font(k.ty.text_xsmall).color(k.c.text_faint))
                    .child(text(t!("ui.free")).font(k.ty.text_xsmall).color(k.c.text_muted).ml(4.0))
                    .child(row().w(120.0).h(5.0).radius(2.5).fill(track_bg).ml(2.0)),
                HubQuota::Info(info) => row()
                    .gap(6.0)
                    .center_y()
                    .child(text(info.clone()).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().min_w(0.0)),
            };

            let pane_btn = |side_key: &str, pane: usize, glyph: &'static Icon, short: &str, help_text: &str, active_here: bool, loc: Location| -> El {
                let bg = if active_here {
                    k.alpha(k.c.text_accent, if k.dark { 0.20 } else { 0.10 })
                } else if k.dark {
                    k.alpha(k.c.text_base, 0.06)
                } else {
                    k.c.bg_base
                };
                let border = if active_here {
                    k.alpha(k.c.text_accent, 0.45)
                } else {
                    k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.12 })
                };
                let ink = if active_here { k.c.text_accent } else { k.c.text_base };
                let icon_ink = if active_here { k.c.text_accent } else { k.c.icon_muted };

                k.interactive(
                    row()
                        .key(format!("{}-{side_key}", c.key))
                        .role("button")
                        .label(help_text.to_string())
                        .help(help_text.to_string())
                        .focusable(true)
                        .focus_ring(2.0, 1.0, k.c.border_focus)
                        .h(28.0)
                        .px(9.0)
                        .gap(5.5)
                        .center_y()
                        .radius(7.0)
                        .fill(bg)
                        .border(1.0, border)
                        .hover(if active_here { k.alpha(k.c.text_accent, if k.dark { 0.28 } else { 0.16 }) } else { k.alpha(k.c.text_base, if k.dark { 0.09 } else { 0.05 }) })
                        .press(k.c.pressed)
                        .cursor(Cursor::Pointer)
                        .child(icon(glyph, 15.0).color(icon_ink))
                        .child(text(short.to_string()).font(k.ty.text_xsmall_medium).color(ink)),
                )
                .on_press(move |s: &mut State| crate::open_account_in_pane(s, pane, loc.clone()))
            };

            let mut actions_bar = row().gap(6.0).center_y();
            match s.settings.pane_layout {
                crate::settings::PaneLayout::One => {
                    actions_bar = actions_bar.child(pane_btn(
                        "open-left",
                        0,
                        &icons::VIEW_ONE_PANE,
                        t!("common.open"),
                        t!("ui.open_this_drive_in_the"),
                        c.in_pane[0],
                        c.open_loc.clone(),
                    ));
                }
                crate::settings::PaneLayout::Two => {
                    actions_bar = actions_bar
                        .child(pane_btn(
                            "open-left",
                            0,
                            &icons::OPEN_LEFT_PANE,
                            t!("common.left"),
                            t!("ui.open_this_drive_in_the_left_pane"),
                            c.in_pane[0],
                            c.open_loc.clone(),
                        ))
                        .child(pane_btn(
                            "open-right",
                            1,
                            &icons::OPEN_RIGHT_PANE,
                            t!("common.right"),
                            t!("ui.open_this_drive_in_the_right_pane"),
                            c.in_pane[1],
                            c.open_loc.clone(),
                        ));
                }
                crate::settings::PaneLayout::Four => {
                    let targets = [
                        ("open-p0", 0, &icons::OPEN_LEFT_PANE, "1", t!("ui.open_in_top_left_pane")),
                        ("open-p1", 1, &icons::OPEN_RIGHT_PANE, "2", t!("ui.open_in_top_right_pane")),
                        ("open-p2", 2, &icons::OPEN_LEFT_PANE, "3", t!("ui.open_in_bottom_left_pane")),
                        ("open-p3", 3, &icons::OPEN_RIGHT_PANE, "4", t!("ui.open_in_bottom_right_pane")),
                    ];
                    for (side_key, idx, glyph, short, help_text) in targets {
                        actions_bar = actions_bar.child(pane_btn(side_key, idx, glyph, short, help_text, c.in_pane[idx], c.open_loc.clone()));
                    }
                }
            }

            let hovered = s.accounts_hovered.as_deref() == Some(c.key.as_str());
            let mut more = row().gap(2.0).center_y().opacity(if hovered { 1.0 } else { 0.0 });
            if let Some(edit_id) = &c.edit_id {
                let id = edit_id.clone();
                more = more.child(
                    k.interactive(
                        row()
                            .key(format!("{}-edit", c.key))
                            .role("button")
                            .label(t!("ui.edit_account"))
                            .help(t!("ui.edit_address_or_credentials"))
                            .focusable(true)
                            .focus_ring(2.0, 1.0, k.c.border_focus)
                            .size(28.0, 28.0)
                            .center()
                            .radius(7.0)
                            .hover(k.alpha(k.c.text_base, 0.08))
                            .press(k.c.pressed)
                            .cursor(Cursor::Pointer)
                            .child(icon(&icons::M_RENAME, 14.0).color(k.c.icon_muted)),
                    )
                    .on_press(move |s: &mut State| crate::servers::ask_edit(s, &id)),
                );
            }

            let target = c.remove_target.clone();
            let prov_name = c.drive_name.clone();
            let who = c.email_or_addr.clone();
            let del_btn = k
                .interactive(
                    row()
                        .key(format!("{}-delete", c.key))
                        .role("button")
                        .label(t!("ui.remove_account"))
                        .help(t!("ui.remove_this_account_from_open"))
                        .focusable(true)
                        .focus_ring(2.0, 1.0, k.c.border_focus)
                        .size(28.0, 28.0)
                        .center()
                        .radius(7.0)
                        .hover(k.alpha(k.c.danger.fg, if k.dark { 0.18 } else { 0.10 }))
                        .press(k.alpha(k.c.danger.fg, if k.dark { 0.26 } else { 0.16 }))
                        .cursor(Cursor::Pointer)
                        .child(icon(&icons::M_DELETE, 14.5).color(k.c.danger.fg)),
                )
                .on_press(move |s: &mut State| {
                    s.dialog = Some(Dialog::RemoveAccount {
                        target: target.clone(),
                        provider: prov_name.clone(),
                        who: who.clone(),
                    });
                });
            // Where an account has no edit button, room for one, so the rows' buttons line up.
            if c.edit_id.is_none() {
                more = more.child(el().size(28.0, 28.0));
            }
            actions_bar = actions_bar.child(more.child(del_btn));

            let hover_key = c.key.clone();
            let card = row()
                .key(format!("hub-card-{}", c.key))
                .w_full()
                .px(16.0)
                .hover(k.alpha(k.c.text_base, 0.03))
                .on_hover_change(move |s: &mut State, inside, _: &mut Tx| {
                    if inside {
                        s.accounts_hovered = Some(hover_key.clone());
                    } else if s.accounts_hovered.as_deref() == Some(hover_key.as_str()) {
                        s.accounts_hovered = None;
                    }
                })
                .py(13.0)
                .gap(14.0)
                .center_y()
                .child(row().size(36.0, 36.0).center().child(icon(c.icon, 30.0)))
                .child(col().grow(1.0).w(0.0).min_w(0.0).gap(5.0).child(head).child(quota_row))
                .child(actions_bar);

            cards = cards.child(card);
        }
        cards
    };

    let scroll = col().key("accounts-scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().pb(16.0).child(list_content));
    let scroll = crate::scrollbars::v_bar(k, "accounts-scroll", scroll).w_full().grow(1.0);

    let main_col = opt_page_fill(k, col().key("accounts-main").grow(1.0).w(0.0).min_w(0.0).h_full().pt(24.0).px(28.0).gap(18.0).child(top_bar).child(scroll));

    row().key("accounts-hub").w_full().grow(1.0).min_h(160.0).child(sidebar).child(main_col)
}
