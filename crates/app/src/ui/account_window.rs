use super::*;

fn cert_copy_button(k: &Kit, fingerprint: String, copied: bool) -> El {
    rune_kit::CopyButton::on_press_tx(move |s: &mut State, tx: &mut Tx| {
        let _ = &*s;
        let value = fingerprint.clone();
        #[cfg(test)]
        {
            s.last_copied = Some(value.clone());
        }
        tx.copy_then(value, |s: &mut State, result: Result<(), rune::CopyError>, tx: &mut Tx| match result {
            Ok(()) => {
                if let Some(f) = &mut s.account_form {
                    f.cert_copy.trigger_tx(rune_kit::CopyButton::DEFAULT_DURATION, tx);
                }
            }
            Err(rune::CopyError::Superseded) => {}
            Err(e) => {
                openexplorer_gdrive::log(&format!("copiar para a área de transferência: {e:?}"));
                if let Some(f) = &mut s.account_form {
                    f.error = Some(t!("actions.couldnt_copy_another_program_is").into());
                }
            }
        });
    })
    .show_label(true)
    .label(t!("common.copy"))
    .copied_label(t!("ui.copied"))
    .variant(ButtonVariant::Neutral)
    .copied(copied)
    .build(k)
    .cursor(Cursor::Pointer)
    .key("cert-copy")
}

/// How many accounts or servers of `provider` are already connected.
fn connected_count(s: &State, provider: crate::servers::Provider) -> usize {
    use crate::servers::Provider;
    match provider {
        Provider::GoogleDrive => s.accounts.len(),
        other => s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv) && Provider::of_server(sv) == other).count(),
    }
}

/// Independent "Registrar conta" / "Editar conta" native window:
/// - Custom sleek titlebar with leading icon + title and native minimize/maximize/close caption controls.
/// - `Step::Pick`: category pill tabs (`Todos`, `Pessoal`, `Empresarial`, `NAS`), top-right search bar
///   (`Pesquisar nuvens`), recessed scrollable container with `"Nuvens populares"` (multi-version
///   popover dropdowns on cards with >1 version) and `"Todas as nuvens A-Z · N"`, plus footer hint.
/// - `Step::Configure`: full-window configuration / OAuth / credentials form with `← Voltar`.
pub fn account_window_view(s: &State, cx: &mut Cx<State>) -> El {
    if s.is_placeholder {
        return el();
    }
    let k = window_kit(s, cx, hover_motion(s));
    let default_form;
    let f = match &s.account_form {
        Some(f) => f.as_ref(),
        None => {
            default_form = crate::servers::Form::new();
            &default_form
        }
    };

    let window_bg = opt_page_color(&k);

    cx.caption_color(k.c.text_base);

    let win_title = account_window_title(f.editing.is_some());

    let title_leading = row()
        .gap(8.0)
        .center_y()
        .child(icon(&icons::TITLE_REGISTER, 15.0).color(k.c.text_base))
        .child(text(win_title).font(k.ty.text_small).color(k.c.text_base));

    let insets = cx.chrome_insets();
    let win_w = cx.layout_with("account-window", |r| r[2]).unwrap_or(980.0);
    let mut layer = Vec::new();

    let picking = f.step == crate::servers::Step::Pick;
    let (titlebar, content) = if picking {
        // Choosing a cloud, the categories' panel runs from the window's top to its bottom, as
        // Opções' sections do: the title heads the panel, and the bar over the page keeps only
        // the window's buttons.
        let head = if insets.height > 0.0 {
            row()
                .key("account-titlebar-lead")
                .w_full()
                .h(insets.height)
                .pl(insets.leading + 8.0)
                .gap(8.0)
                .center_y()
                .window_drag()
                .child(title_leading)
        } else {
            el()
        };
        let mut page_insets = insets;
        page_insets.leading = 0.0;
        let page_bar = rune_kit::WindowTitlebar::from_insets(page_insets).key("account-titlebar").fill(opt_page_color(&k)).build(&k);
        (el(), account_pick_body(s, &k, f, win_w, head, page_bar, &mut layer))
    } else {
        let titlebar = rune_kit::WindowTitlebar::from_insets(insets).key("account-titlebar").leading_padding(14.0).fill(window_bg).leading(title_leading).build(&k);
        (titlebar, account_configure_body(s, &k, f, &mut layer))
    };
    // Linux: the fields' Recortar, Copiar, Colar (keys, codes, passwords), drawn in the window.
    if let Some(request) = &s.account_popup {
        fallback_menu(request, |s| s.account_popup = None, &k, &mut layer);
    }

    let root = col()
        .key("account-window")
        .w_full()
        .h_full()
        .fill(window_bg)
        .child(titlebar)
        .child(content)
        .hover_motion_within(hover_motion(s), hover_motion(s));

    window_root(root, layer, window_bg)
}

/// The account window's title: Editar conta for an account or server being edited.
pub fn account_window_title(editing: bool) -> &'static str {
    if editing { t!("ui.edit_account") } else { t!("ui.add_account_title") }
}

fn close_account_win(s: &mut State, _: &mut Tx) {
    crate::telegram::abort_pending();
    s.close_account_form();
}

fn account_part(s: &mut State, pick: fn(&mut crate::servers::Form) -> &mut rune::TextEdit) -> &mut rune::TextEdit {
    match &mut s.account_form {
        Some(f) => pick(f),
        None => &mut s.name_edit,
    }
}

fn account_pick_body(
    s: &State,
    k: &Kit,
    f: &crate::servers::Form,
    win_w: f32,
    head: El,
    page_bar: El,
    layer: &mut Vec<El>,
) -> El {
    use crate::servers::Category;

    // Down the left, as Opções' sections: Pesquisar nuvens over the categories.
    let search_trailing: El = if f.filter.text.is_empty() {
        el()
    } else {
        row()
            .key("clear-search")
            .role("button")
            .label(t!("ui.clear_search"))
            .size(20.0, 20.0)
            .center()
            .radius(4.0)
            .hover(k.c.hover)
            .cursor(Cursor::Pointer)
            .on_press(crate::servers::clear_filter)
            .child(icon(k.glyph.close, 12.0).color(k.c.icon_muted))
    };
    let search_box = row()
        .key("cloud-search")
        .w_full()
        .h(30.0)
        .pl(2.0)
        .pr(6.0)
        .center_y()
        .radius(k.radius.md)
        .fill(rune::oklch(if k.dark { 0.2002 } else { 0.9491 }, 0.0, 0.0))
        .border(1.0, rune::oklch(if k.dark { 0.2645 } else { 0.8234 }, 0.0, 0.0))
        .child(
            rune_kit::TextInput::new(&f.filter)
                .plain()
                .width(None)
                .height(28.0)
                .leading_icon(&icons::SEARCH)
                .label(t!("ui.search_clouds"))
                .placeholder(t!("ui.search_clouds"))
                .on_edit(|s: &mut State| account_part(s, |f| &mut f.filter))
                .on_change(|s: &mut State, _: &mut Tx| crate::servers::close_group(s))
                .on_submit(|s: &mut State, _: &mut Tx| crate::servers::submit_filter(s))
                .build(k),
        )
        .child(search_trailing);

    let mut tabs = col().key("cat-tabs").w_full().gap(2.0);
    for cat in Category::ALL {
        let on = f.category == cat;
        tabs = tabs.child(
            opt_nav_item(k, format!("cat-{cat:?}"), cat.label(), Some(cat.icon()), on)
                .role("tab")
                .label(cat.label())
                .checked(on)
                .focusable(true)
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .on_press(move |s: &mut State| crate::servers::set_category(s, cat)),
        );
    }
    let sidebar = col()
        .key("picker-sidebar")
        .w(220.0)
        .h_full()
        .px(6.0)
        .pb(8.0)
        .gap(2.0)
        .fill(opt_nav_fill(k))
        .border_sides([0.0, 1.0, 0.0, 0.0], opt_line(k))
        .child(head)
        .child(col().w_full().px(2.0).pt(4.0).pb(10.0).child(search_box))
        .child(tabs);

    // Responsive column counts as the independent window is resized: the page is the window
    // less the categories down the left and its margins.
    let page_w = win_w - 220.0 - 56.0;
    let pop_cols = if page_w >= 780.0 {
        4
    } else if page_w >= 480.0 {
        3
    } else {
        2
    };
    let all_cols = if page_w >= 840.0 {
        5
    } else if page_w >= 600.0 {
        4
    } else {
        3
    };

    let popular = f.visible_popular();
    let variants = f.visible_variants();

    // The tiles as Opções' cards: a step off the page, a quiet fill on hover and while open.
    let tile_bg = k.alpha(k.c.text_base, if k.dark { 0.065 } else { 0.04 });
    let tile_hover = k.alpha(k.c.text_base, if k.dark { 0.09 } else { 0.065 });
    let tile_open = k.alpha(k.c.text_base, if k.dark { 0.11 } else { 0.08 });
    let item_hover = k.alpha(k.c.text_base, 0.05);

    // The arrows move between the cards by where they're drawn, as Tab does in order; the
    // search field keeps its own.
    let mut scroll_inner = opt_page(k, "catalog-sections", f.category.label()).directional_focus();

    if variants.is_empty() {
        let trimmed = f.filter.text.trim().trim_matches('"');
        let is_url = crate::servers::parse_address(trimmed).is_some();
        let msg = if is_url {
            tr!("ui.address_trimmed_recognized_click_below", trimmed)
        } else {
            tr!("ui.no_cloud_found_for_trim", trim = f.filter.text.trim())
        };
        let act = if is_url {
            Button::new(t!("ui.set_up_address")).variant(ButtonVariant::Submit).on_press(crate::servers::submit_filter).build(k).cursor(Cursor::Pointer).default_button()
        } else {
            Button::new(t!("ui.clear_search")).variant(ButtonVariant::Neutral).on_press(crate::servers::clear_filter).build(k).cursor(Cursor::Pointer)
        };
        scroll_inner = scroll_inner.child(
            opt_surface(k, col().key("empty-grid").w_full().min_h(200.0).padding(24.0).gap(12.0).center())
                .child(text(msg).font(k.ty.text_small).color(k.c.text_muted).align(Align::Center).wrap().w_full())
                .child(act),
        );
    } else {
        // Section 1: "Nuvens populares"
        if !popular.is_empty() {
            let mut pop_grid = col().key("popular-grid").w_full().gap(10.0);
            for (r_idx, chunk) in popular.chunks(pop_cols).enumerate() {
                let mut line = row().key(format!("pop-row-{r_idx}")).w_full().gap(10.0);
                for (provider, versions) in chunk {
                    let provider = *provider;
                    let multi = versions.len() > 1;
                    let is_open = multi && f.open_group == Some(provider);
                    let anchor_key = format!("pop-card-{}", provider.label());
                    let connected = connected_count(s, provider);

                    let labels_col = if multi {
                        let ver_txt = tn!("ui.version_count", versions.len());
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(1.0)
                            .child(text(provider.label()).font(k.ty.text_small_medium).color(k.c.text_base).truncate().min_w(0.0))
                            .child(text(ver_txt).font(k.ty.caption()).color(k.c.text_muted).truncate().min_w(0.0))
                    } else {
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .child(text(provider.label()).font(k.ty.text_small_medium).color(k.c.text_base).truncate().min_w(0.0))
                    };

                    let mut card = row()
                        .key(anchor_key.clone())
                        .role("button")
                        .label(provider.label())
                        .expanded(is_open)
                        .focusable(true)
                        .focus_ring(2.0, 1.0, k.c.border_focus)
                        .grow(1.0)
                        .w(0.0)
                        .min_w(0.0)
                        .h(58.0)
                        .pl(16.0)
                        .pr(14.0)
                        .gap(12.0)
                        .center_y()
                        .radius(10.0)
                        .instant_changes()
                        .transition_motion(Anim::INSTANT, Anim::INSTANT)
                        .fill(if is_open { tile_open } else { tile_bg })
                        .hover_fill(if is_open { tile_open } else { tile_hover })
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State| crate::servers::toggle_group(s, provider))
                        .child(icon(provider.icon(), 26.0))
                        .child(labels_col);

                    if connected > 0 && !multi {
                        card = card.child(el().size(6.0, 6.0).radius(3.0).fill(k.c.success.fg));
                    }

                    if multi {
                        card = card.child(icon(k.glyph.chevron_down, 16.0).color(k.c.icon_base));
                    }

                    // The versions, in a menu drawn as Opções' menus are, under the card.
                    if is_open {
                        layer.push(rune_kit::scrim("group-menu-scrim", crate::servers::close_group));
                        let mut menu_rows = col().key("group-menu-list").w(316.0).padding(5.0).gap(2.0);
                        for &v in versions {
                            let opt = row()
                                .key(format!("opt-{}", v.label()))
                                .role("menuitem")
                                .label(format!("{} — {}", v.label(), v.description()))
                                .focusable(true)
                                .focus_ring(2.0, 1.0, k.c.border_focus)
                                .w_full()
                                .px(10.0)
                                .py(8.0)
                                .gap(12.0)
                                .center_y()
                                .radius(7.0)
                                .instant_changes()
                                .transition_motion(Anim::INSTANT, Anim::INSTANT)
                                .hover_fill(item_hover)
                                .cursor(Cursor::Pointer)
                                .on_press(move |s: &mut State| crate::servers::pick_variant(s, v))
                                .child(icon(v.icon(), 24.0))
                                .child(
                                    col()
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .gap(2.0)
                                        .child(text(v.label()).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0))
                                        .child(text(v.description()).font(k.ty.caption()).color(k.c.text_muted).truncate().min_w(0.0)),
                                );
                            menu_rows = menu_rows.child(opt);
                        }
                        let surface = menu_rows
                            .radius(10.0)
                            .fill(if k.dark { rune::oklch(0.215, 0.0, 0.0) } else { k.c.bg_base })
                            .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.08 }))
                            .box_shadow(rune::Shadow { y: 8.0, blur: 24.0, color: k.dark_a(if k.dark { 0.40 } else { 0.14 }), ..Default::default() });
                        layer.push(rune_kit::popover::anchored(k, surface, &anchor_key, rune_kit::Placement::BottomStart, 6.0));
                    }

                    line = line.child(card);
                }
                for filler in chunk.len()..pop_cols {
                    // As padded as a card, so the space shares out alike and the columns line up.
                    line = line.child(el().key(format!("pop-filler-{r_idx}-{filler}")).grow(1.0).w(0.0).min_w(0.0).pl(16.0).pr(14.0));
                }
                pop_grid = pop_grid.child(line);
            }

            scroll_inner = scroll_inner.child(opt_group(k, Some(t!("ui.popular_clouds")), pop_grid.key("sec-popular"), None));
        }

        // Section 2: "Todas as nuvens A-Z · N", in one card.
        let mut az_grid = col().key("az-grid").w_full().padding(8.0).gap(2.0);
        for (r_idx, chunk) in variants.chunks(all_cols).enumerate() {
            let mut line = row().key(format!("az-row-{r_idx}")).w_full().gap(4.0);
            for &variant in chunk {
                let item = row()
                    .key(format!("az-{}", variant.label()))
                    .role("button")
                    .label(format!("{} — {}", variant.label(), variant.description()))
                    .focusable(true)
                    .focus_ring(2.0, 1.0, k.c.border_focus)
                    .grow(1.0)
                    .w(0.0)
                    .min_w(0.0)
                    .h(38.0)
                    .px(8.0)
                    .gap(10.0)
                    .center_y()
                    .radius(7.0)
                    .instant_changes()
                    .transition_motion(Anim::INSTANT, Anim::INSTANT)
                    .hover_fill(item_hover)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State| crate::servers::pick_variant(s, variant))
                    .child(icon(variant.icon(), 21.0))
                    .child(text(variant.label()).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0).grow(1.0));
                line = line.child(item);
            }
            for filler in chunk.len()..all_cols {
                line = line.child(el().key(format!("az-filler-{r_idx}-{filler}")).grow(1.0).w(0.0).min_w(0.0).px(8.0));
            }
            az_grid = az_grid.child(line);
        }
        let az_label = tr!("ui.all_clouds_count", number = variants.len());
        let waiting_oauth = s.login.is_some() || s.servers.onedrive.login.is_some() || s.servers.dropbox_login.is_some() || s.servers.box_login.is_some();
        let note = if waiting_oauth {
            t!("ui.waiting_for_authorization_in_the")
        } else {
            t!("ui.not_on_the_list_many")
        };
        scroll_inner = scroll_inner.child(opt_group(k, Some(&az_label), opt_card(k, "sec-all").child(az_grid), Some(note)));
    }

    let scroll = col().key("picker-scroll").w_full().h_full().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().px(28.0).pt(20.0).pb(28.0).child(scroll_inner));
    let main = opt_page_fill(
        k,
        col().key("picker-page").grow(1.0).w(0.0).min_w(0.0).h_full().child(page_bar).child(crate::scrollbars::v_bar(k, "picker-scroll", scroll).w_full().grow(1.0).min_h(0.0)),
    );

    row()
        .key("picker-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(sidebar)
        .child(main)
}

fn account_password_eye(k: &Kit, revealed: bool) -> El {
    eye_toggle(k, "pass-eye", revealed, |s| {
        if let Some(f) = &mut s.account_form {
            f.reveal_password = !f.reveal_password;
        }
    })
}

fn account_actions(k: &Kit, primary: El) -> El {
    row()
        .key("actions")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0))
        .child(Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close_account_win).build(k).cursor(Cursor::Pointer))
        .child(primary)
}

fn account_error(k: &Kit, error: Option<&str>) -> Option<El> {
    error.map(|e| text(e.to_string()).key("error").font(k.ty.text_small).color(k.c.danger.fg).wrap().w_full().min_w(0.0))
}

fn account_configure_body(
    s: &State,
    k: &Kit,
    f: &crate::servers::Form,
    layer: &mut Vec<El>,
) -> El {
    use crate::servers::{Form, Provider};
    use crate::tips::{self, Body};
    use openexplorer_remote::Protocol;

    let proto = f.effective_protocol();
    let (summary, badge_text) = match (f.provider, proto) {
        (Provider::GoogleDrive, _) => (t!("ui.secure_oauth_2_0_sign"), "OAuth 2.0"),
        (Provider::OneDrive, _) => (t!("ui.personal_work_or_school_accounts"), "OAuth 2.0"),
        (Provider::Mega, _) => (t!("ui.end_to_end_encryption_files"), "E2EE"),
        (Provider::Dropbox, _) => (t!("ui.secure_oauth_2_0_pkce"), "OAuth 2.0"),
        (Provider::Box, _) => crate::box_cloud::summary(),
        (Provider::B2, _) => crate::b2::summary(),
        (Provider::Telegram, _) => crate::telegram::summary(),
        (Provider::S3, _) => crate::s3::summary(f.s3_preset),
        (Provider::Seafile, _) => crate::seafile::summary(),
        (Provider::Nextcloud, Protocol::Davs) => (t!("ui.nextcloud_server_encrypted_connection"), "HTTPS"),
        (Provider::Nextcloud, _) => (t!("ui.nextcloud_server_unencrypted_connection"), "HTTP"),
        (Provider::OwnCloud, Protocol::Davs) => (t!("ui.owncloud_server_encrypted_connection"), "HTTPS"),
        (Provider::OwnCloud, _) => (t!("ui.owncloud_server_unencrypted_connection"), "HTTP"),
        (Provider::Sftp, _) => (t!("ui.secure_transfer_over_ssh_default"), "SSH"),
        (Provider::Smb, _) => (t!("ui.smb_summary"), "SMB"),
        (Provider::Ftp, Protocol::Ftps) => (t!("ui.explicit_or_implicit_ftp_with"), "FTPS"),
        (Provider::Ftp, _) => (t!("ui.standard_ftp_turn_on_ssl"), "FTP"),
        (Provider::WebDav, Protocol::Davs) => (t!("ui.secure_webdav_server_default_port"), "HTTPS"),
        (Provider::WebDav, _) => (t!("ui.unencrypted_webdav_server_default_port"), "HTTP"),
        (Provider::Service(b), _) => (crate::services::of(b).map_or("WebDAV", |svc| svc.about()), "HTTPS"),
    };

    let badge_variant = if f.provider != Provider::GoogleDrive && proto.plain() {
        rune_kit::BadgeVariant::Neutral
    } else {
        rune_kit::BadgeVariant::Subtle
    };

    let banner_title = f.variant_label.unwrap_or_else(|| f.provider.label());
    let about = match f.provider {
        Provider::GoogleDrive => Some(t!("ui.when_you_continue_the_browser_opens")),
        Provider::OneDrive => Some(crate::onedrive::intro(f)),
        Provider::Dropbox => Some(crate::dropbox::intro()),
        Provider::Box => Some(crate::box_cloud::intro()),
        Provider::Telegram => Some(crate::telegram::intro()),
        _ => None,
    };
    let about = about.map(|words| tips::hover_tip(k, f.tip.as_ref(), account_tip, "about", Body::new(t!("ui.how_it_works")).about(words), layer));
    // The cloud being set up, in a card at the page's top, as the clouds' tiles are drawn.
    let banner = opt_surface(k, row().key("provider-banner").w_full().px(14.0).py(12.0).gap(12.0).center_y())
        .child(icon(f.icon(), 32.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(text(banner_title).font(k.ty.text_small_medium).color(k.c.text_base))
                .child(text(summary).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0)),
        )
        .child(rune_kit::Badge::new(badge_text).variant(badge_variant).standard().build(k))
        .children(about);

    let (inner, actions) = match f.provider {
        Provider::OneDrive => crate::onedrive::configure(s, k, f, banner, close_account_win, layer),
        Provider::Dropbox => crate::dropbox::account_step(s, k, f, banner, close_account_win, layer),
        Provider::Box => crate::box_cloud::account_step(s, k, f, banner, close_account_win, layer),
        Provider::B2 => crate::b2::form(k, f, banner, account_password_eye(k, f.reveal_password), close_account_win, layer),
        Provider::Telegram => crate::telegram::form(k, f, banner, account_password_eye(k, f.reveal_password), layer),
        Provider::S3 => crate::s3::form(k, f, banner, account_password_eye(k, f.reveal_password), close_account_win, layer),
        Provider::Seafile => crate::seafile::form(k, f, banner, account_password_eye(k, f.reveal_password), close_account_win, layer),
        Provider::GoogleDrive => {
            let mut inner = col().w_full().gap(16.0).child(banner);
            if !s.accounts.is_empty() {
                let emails: Vec<&str> = s.accounts.iter().map(|a| a.email.as_str()).collect();
                inner = inner.child(acct_connected(k, "connected-drives", &emails));
            }

            if f.custom_oauth {
                let id_input = rune_kit::TextInput::new(&f.client_id)
                    .width(None)
                    .label(t!("ui.client_id_or_the_full"))
                    .placeholder(t!("ui.123456_abc_apps_googleusercontent_com"))
                    .on_edit(|s: &mut State| account_part(s, |f| &mut f.client_id))
                    .on_submit(|s: &mut State, tx: &mut Tx| crate::servers::submit_google(s, tx));
                let secret_eye = eye_toggle(k, "secret-eye", f.reveal_secret, |s| {
                    if let Some(f) = &mut s.account_form {
                        f.reveal_secret = !f.reveal_secret;
                    }
                });
                let secret_input = rune_kit::TextInput::new(&f.client_secret)
                    .width(None)
                    .label("Client Secret")
                    .placeholder(t!("ui.gocspx_not_needed_if_you"))
                    .revealed(f.reveal_secret)
                    .trailing(secret_eye)
                    .on_edit(|s: &mut State| account_part(s, |f| &mut f.client_secret))
                    .on_submit(|s: &mut State, tx: &mut Tx| crate::servers::submit_google(s, tx));
                let how = Body::new(t!("ui.create_the_oauth_client"))
                    .step(t!("ui.open_the_google_cloud_console_at"))
                    .step(t!("ui.create_an_oauth_client_id_credential"))
                    .step(t!("ui.copy_the_client_id_and_the"))
                    .link(t!("ui.open_google_cloud_console"), "https://console.cloud.google.com/apis/credentials");
                let card = opt_card(k, "oauth-box")
                    .child(acct_line(k, "client-id", t!("ui.client_id_or_json"), id_input.build(k)))
                    .child(opt_divider(k))
                    .child(acct_line(k, "client-secret", "Client Secret", secret_input.build(k)));
                let tip = tips::tip(k, f.tip.as_ref(), account_tip, "drive-oauth", how, layer);
                inner = inner.child(acct_group(k, t!("ui.oauth_client_desktop_app"), Some(tip), card));
            } else {
                let change = Button::new(t!("ui.change_client_id"))
                    .variant(ButtonVariant::Neutral)
                    .on_press(|s: &mut State| {
                        if let Some(f) = &mut s.account_form {
                            f.custom_oauth = true;
                            f.client_id.focused = true;
                        }
                    })
                    .build(k).cursor(Cursor::Pointer);
                inner = inner.child(acct_ready(k, "oauth-ready", t!("ui.oauth_client_set_up"), t!("dropbox.ready_to_connect"), change));
            }

            let inner = inner.children(account_error(k, f.error.as_deref()));
            let connect = Button::new(t!("common.connect_in_browser")).variant(ButtonVariant::Submit).on_press(crate::servers::submit_google).build(k).cursor(Cursor::Pointer).default_button();
            (inner, account_actions(k, connect))
        }
        Provider::Mega => {
            let email_input = rune_kit::TextInput::new(&f.user)
                .width(None)
                .label(t!("ui.e_mail"))
                .placeholder(t!("ui.you_example_com"))
                .on_edit(|s: &mut State| account_part(s, |f| &mut f.user))
                .on_submit(|s: &mut State, _: &mut Tx| crate::mega::submit(s))
                .build(k);
            let pass_input = rune_kit::TextInput::new(&f.password)
                .width(None)
                .label(t!("common.password"))
                .revealed(f.reveal_password)
                .trailing(account_password_eye(k, f.reveal_password))
                .on_edit(|s: &mut State| account_part(s, |f| &mut f.password))
                .on_submit(|s: &mut State, _: &mut Tx| crate::mega::submit(s))
                .build(k);
            let mut card = opt_card(k, "mega-card")
                .child(acct_line(k, "mega-email", t!("ui.e_mail"), email_input))
                .child(opt_divider(k))
                .child(acct_line(k, "mega-password", t!("common.password"), pass_input));
            if f.needs_code {
                let code_input = rune_kit::TextInput::new(&f.code)
                    .width(None)
                    .label(t!("ui.verification_code"))
                    .placeholder("123456")
                    .on_edit(|s: &mut State| account_part(s, |f| &mut f.code))
                    .on_submit(|s: &mut State, _: &mut Tx| crate::mega::submit(s))
                    .build(k);
                card = card.child(opt_divider(k)).child(acct_line(k, "mega-code", t!("ui.code_authenticator"), code_input));
            }
            let mut inner = col().w_full().gap(16.0).child(banner).child(acct_group(k, t!("ui.account"), None, card)).child(acct_lock(
                k,
                t!("ui.the_password_isnt_saved_only_the"),
            ));
            let checking = f.checking.is_some();
            if checking {
                let wait = t!("ui.connecting_mega_asks_for_a");
                inner = inner.child(acct_note(k, wait).key("mega-wait"));
            }
            let inner = inner.children(account_error(k, f.error.as_deref()));
            let connect = if checking {
                Button::new(t!("common.connecting")).variant(ButtonVariant::Submit).disabled(true).build(k).cursor(Cursor::Pointer)
            } else {
                Button::new(t!("common.connect")).variant(ButtonVariant::Submit).on_press(crate::mega::submit).build(k).cursor(Cursor::Pointer).default_button()
            };
            (inner, account_actions(k, connect))
        }
        Provider::Sftp | Provider::Smb | Provider::Ftp | Provider::WebDav | Provider::Nextcloud | Provider::OwnCloud | Provider::Service(_) => {
            let service = match f.provider {
                Provider::Service(b) => crate::services::of(b),
                _ => None,
            };
            let input = |label: &str, edit: &rune::TextEdit, placeholder: &str, pick: fn(&mut Form) -> &mut rune::TextEdit| {
                rune_kit::TextInput::new(edit).width(None).label(label).placeholder(placeholder).on_edit(move |s: &mut State| account_part(s, pick)).on_submit(|s: &mut State, _: &mut Tx| crate::servers::submit(s)).build(k)
            };
            let line = |key: &'static str, label: &str, control: El| acct_line(k, key, label, control);
            let field = |key: &'static str, label: &str, edit: &rune::TextEdit, placeholder: &str, pick: fn(&mut Form) -> &mut rune::TextEdit| {
                line(key, label, input(label, edit, placeholder, pick))
            };

            let password_label = match (f.editing.is_some(), f.provider) {
                (true, _) => t!("ui.password_empty_keep_the_saved"),
                (false, Provider::Service(_)) => service.map_or(t!("common.password"), |svc| svc.password_label()),
                (false, Provider::Nextcloud | Provider::OwnCloud) => t!("ui.password_or_app_password"),
                (false, _) => t!("common.password"),
            };
            let password_field = line(
                "password",
                password_label,
                rune_kit::TextInput::new(&f.password)
                    .width(None)
                    .label(password_label)
                    .revealed(f.reveal_password)
                    .trailing(account_password_eye(k, f.reveal_password))
                    .on_edit(|s: &mut State| account_part(s, |f| &mut f.password))
                    .on_submit(|s: &mut State, _: &mut Tx| crate::servers::submit(s))
                    .build(k),
            );

            let port_hint = proto.default_port().to_string();
            let host_hint = match f.provider {
                Provider::Nextcloud => t!("ui.cloud_example_com_or_https"),
                Provider::OwnCloud => t!("ui.owncloud_example_com_or_https"),
                Provider::Sftp => t!("ui.sftp_host_hint"),
                Provider::Smb => t!("ui.smb_host_hint"),
                Provider::Ftp => t!("ui.ftp_host_hint"),
                Provider::WebDav | Provider::GoogleDrive | Provider::Mega | Provider::Dropbox | Provider::B2 | Provider::Box | Provider::OneDrive | Provider::Telegram | Provider::S3 | Provider::Seafile => t!("ui.webdav_host_hint"),
                Provider::Service(_) => match service.map(|svc| svc.host) {
                    Some(crate::services::Host::Part { hint, .. }) => openexplorer_i18n::text(hint),
                    Some(crate::services::Host::Pasted { hint }) => hint,
                    _ => "",
                },
            };
            let folder_hint = match f.provider {
                Provider::Nextcloud | Provider::OwnCloud => t!("ui.remote_php_webdav_automatic_if"),
                Provider::WebDav => t!("ui.dav_or_remote_php_dav"),
                Provider::Service(_) => match service.map(|svc| svc.root) {
                    Some(root) if !root.is_empty() => root,
                    _ => t!("ui.the_top_folder_if_empty"),
                },
                Provider::Sftp => t!("ui.the_home_folder_if_empty"),
                Provider::Smb => t!("ui.smb_folder_hint"),
                Provider::Ftp | Provider::GoogleDrive | Provider::Mega | Provider::Dropbox | Provider::B2 | Provider::Box | Provider::OneDrive | Provider::Telegram | Provider::S3 | Provider::Seafile => t!("ui.the_login_folder_if_empty"),
            };
            let name_hint = match f.provider {
                Provider::Nextcloud => t!("ui.nextcloud_server_if_empty"),
                Provider::OwnCloud => t!("ui.owncloud_server_if_empty"),
                Provider::Service(_) => service.map_or("", |svc| svc.name),
                Provider::Smb => t!("ui.smb_name_hint"),
                _ => t!("ui.the_servers_address_if_empty"),
            };
            let user_hint = match proto {
                Protocol::Ftp | Protocol::Ftps => t!("ui.anonymous_if_empty"),
                Protocol::Smb => t!("ui.smb_user_hint"),
                _ => "",
            };

            let mut inner = col().w_full().gap(16.0).child(banner);
            // The server and how to sign in to it, in one card.
            let mut server = opt_card(k, "server-card");
            // A ready-made service needs no port, and its server only when it's the account's own:
            // the part of it to type, under the name the provider gives it.
            let host_row = match service.map(|svc| svc.host) {
                None => Some(line(
                    "host",
                    t!("ui.server"),
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(row().grow(1.0).w(0.0).min_w(0.0).child(input(t!("ui.server"), &f.host, host_hint, |f| &mut f.host)))
                        .child(text(t!("ui.port")).font(k.ty.text_small).color(k.c.text_muted))
                        .child(row().key("port").w(76.0).child(input(t!("ui.port"), &f.port, &port_hint, |f| &mut f.port))),
                )),
                Some(crate::services::Host::Part { label, .. }) => Some(field("host", openexplorer_i18n::text(label), &f.host, host_hint, |f| &mut f.host)),
                Some(crate::services::Host::Pasted { .. }) => Some(field("host", t!("common.webdav_address"), &f.host, host_hint, |f| &mut f.host)),
                Some(crate::services::Host::Fixed(_) | crate::services::Host::FromUser(_)) => None,
            };
            if let Some(host_row) = host_row {
                server = server.child(host_row).child(opt_divider(k));
            }
            if f.provider == Provider::Smb {
                server = server.child(field("folder", t!("ui.shared_folder"), &f.folder, folder_hint, |f| &mut f.folder)).child(opt_divider(k));
            }
            let user_label = service.map_or(t!("ui.user_name"), |svc| svc.user_label());
            server = server.child(field("user", user_label, &f.user, user_hint, |f| &mut f.user)).child(opt_divider(k)).child(password_field);

            // The connection's security, as a switch in the server's card.
            match f.provider {
                Provider::Ftp => {
                    server = server.child(opt_divider(k)).child(
                        opt_switch_row(
                            k,
                            "tls-row",
                            t!("ui.use_ssl_tls_ftps"),
                            t!("ui.encrypts_the_login_and_files"),
                            None,
                            proto == Protocol::Ftps,
                            crate::servers::toggle_tls,
                        )
                        .key("tls-toggle"),
                    );
                }
                Provider::WebDav | Provider::Nextcloud | Provider::OwnCloud => {
                    server = server.child(opt_divider(k)).child(
                        opt_switch_row(
                            k,
                            "tls-row",
                            t!("ui.use_a_secure_ssl_tls"),
                            t!("ui.keeps_the_password_and_files"),
                            None,
                            proto == Protocol::Davs,
                            crate::servers::toggle_tls,
                        )
                        .key("tls-toggle"),
                    );
                }
                Provider::Sftp | Provider::Smb | Provider::GoogleDrive | Provider::Mega | Provider::Dropbox | Provider::B2 | Provider::Box | Provider::OneDrive | Provider::Telegram | Provider::S3 | Provider::Seafile | Provider::Service(_) => {}
            }
            let how = if proto == Protocol::Sftp {
                Some(t!("ui.with_no_password_or_key"))
            } else if f.provider == Provider::Smb {
                Some(t!("ui.smb_sign_in"))
            } else if let Some(svc) = service {
                Some(svc.note()).filter(|n| !n.is_empty())
            } else if matches!(f.provider, Provider::Nextcloud | Provider::OwnCloud) {
                Some(t!("ui.if_your_account_uses_two_step"))
            } else {
                None
            };
            let tip = how.map(|words| tips::hover_tip(k, f.tip.as_ref(), account_tip, "server", Body::new(t!("ui.signing_in")).about(words), layer));
            inner = inner.child(acct_group(k, t!("ui.server"), tip, server));

            // The rest, optional, in a second card.
            let mut more = opt_card(k, "more-card");
            if f.provider != Provider::Smb {
                more = more.child(field("folder", t!("ui.start_folder"), &f.folder, folder_hint, |f| &mut f.folder)).child(opt_divider(k));
            }
            if proto == Protocol::Sftp {
                more = more
                    .child(field("key", t!("ui.ssh_key"), &f.key, t!("ui.c_users_you_ssh_id"), |f| &mut f.key))
                    .child(opt_divider(k));
            }

            let connections_hint = tr!("ui.usual_connections_1_to_most_connections", usual_connections = openexplorer_remote::USUAL_CONNECTIONS, most_connections = openexplorer_remote::MOST_CONNECTIONS);
            more = more
                .child(field("name", t!("ui.name_in_the_tree"), &f.name, name_hint, |f| &mut f.name))
                .child(opt_divider(k))
                .child(field("connections", t!("ui.simultaneous_connections"), &f.connections, &connections_hint, |f| &mut f.connections));
            inner = inner.child(acct_group(k, t!("common.options"), None, more));

            let active_fp = f.active_trusted();
            if let (Some(fp), None) = (active_fp, &f.untrusted) {
                inner = inner.child(
                    row()
                        .w_full()
                        .gap(10.0)
                        .center_y()
                        .child(
                            text(tr!("ui.trusted_certificate_sha_256_fingerprint", fingerprint_lines = fingerprint_lines(fp)))
                                .font(k.ty.text_xsmall)
                                .color(k.c.text_muted)
                                .selectable(true)
                                .selection_color(k.selection())
                                .wrap_anywhere()
                                .grow(1.0)
                                .w(0.0)
                                .min_w(0.0),
                        )
                        .child(cert_copy_button(k, fp.to_string(), f.cert_copy.is_copied())),
                );
            }
            if proto.plain() {
                let secure_alt = if proto == Protocol::Ftp { t!("ui.ssl_tls_ftps_or_sftp") } else { "HTTPS (SSL/TLS)" };
                inner = inner.child(warn_strip(
                    k,
                    "plain-warn",
                    &tr!("ui.label_isnt_encrypted_the_password", label = proto.label(), secure_alt),
                ));
            }
            inner = inner.children(account_error(k, f.error.as_deref()));
            if let Some(r) = &f.untrusted {
                let changed = active_fp.is_some_and(|old| old != r.fingerprint);
                let lead = if changed {
                    tr!("ui.the_servers_certificate_has_changed", why = r.why)
                } else {
                    tr!("ui.the_servers_certificate_why_this", why = r.why)
                };
                let fp_font = rune::TextStyle { size: k.text_size(11.5), line_height: k.text_size(16.0), ..k.ty.mono };
                let warn = rune_kit::Callout::warning()
                    .icon(&icons::TRIANGLE_ALERT)
                    .description(lead)
                    .description_font(k.ty.text_small)
                    .child(
                        row()
                            .w_full()
                            .pt(4.0)
                            .gap(10.0)
                            .center_y()
                            .child(
                                text(format!("SHA-256: {}", fingerprint_lines(&r.fingerprint)))
                                    .font(fp_font)
                                    .color(k.c.text_base)
                                    .selectable(true)
                                    .selection_color(k.selection())
                                    .wrap_anywhere()
                                    .grow(1.0)
                                    .w(0.0)
                                    .min_w(0.0),
                            )
                            .child(cert_copy_button(k, r.fingerprint.clone(), f.cert_copy.is_copied())),
                    )
                    .build(k)
                    .key("untrusted");
                inner = inner.child(warn);
            }

            let checking = f.checking.is_some();
            let save_label = if f.editing.is_some() { t!("common.save") } else { t!("common.connect") };
            let save_el = match (&f.untrusted, checking) {
                (_, true) => Button::new(t!("common.connecting")).variant(ButtonVariant::Submit).disabled(true).build(k).cursor(Cursor::Pointer),
                (Some(_), false) => Button::new(t!("ui.trust_and_save")).variant(ButtonVariant::Danger).on_press(crate::servers::trust).build(k).cursor(Cursor::Pointer).default_button(),
                (None, false) => Button::new(save_label).variant(ButtonVariant::Submit).on_press(crate::servers::submit).build(k).cursor(Cursor::Pointer).default_button(),
            };
            (inner, account_actions(k, save_el))
        }
    };

    let mut column = col().w_full().max_w(600.0).gap(12.0);
    if f.editing.is_none() {
        let checking = f.checking.is_some();
        let back = row()
            .key("configure-back")
            .role("button")
            .label(t!("ui.all_clouds"))
            .focusable(!checking)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .h(28.0)
            .px(6.0)
            .gap(6.0)
            .center_y()
            .radius(7.0)
            .hover_fill(k.alpha(k.c.text_base, 0.05))
            .cursor(Cursor::Pointer)
            .child(icon(&icons::BACK, 15.0).color(k.c.icon_muted))
            .child(text(t!("ui.all_clouds")).font(k.ty.text_small).color(k.c.text_muted));
        column = column.child(row().w_full().child(if checking { back.opacity(0.5) } else { back.on_press(crate::servers::back_to_pick) }));
    }
    let centered_inner = row().w_full().justify_center().px(24.0).pt(14.0).pb(22.0).child(column.child(inner));

    let centered_footer = row()
        .key("configure-footer")
        .w_full()
        .justify_center()
        .px(24.0)
        .py(12.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], opt_line(k))
        .child(col().w_full().max_w(600.0).child(actions));

    opt_page_fill(k, col()
        .key("configure-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], opt_line(k)))
        .child(
            col()
                .key("configure-panel-wrap")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(
                    col()
                        .key("configure-panel")
                        .w_full()
                        .h_full()
                        .min_h(0.0)
                        .child(
                            crate::scrollbars::v_bar(
                                k,
                                "configure-scroll",
                                col().key("configure-scroll").w_full().h_full().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(centered_inner),
                            )
                            .w_full()
                            .h_full(),
                        ),
                ),
        )
        .child(centered_footer)
}
