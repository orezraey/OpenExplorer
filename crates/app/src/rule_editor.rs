//! The Adicionar regra / Editar regra window of Renomear › Regras, drawn as Opções: the rules
//! down the left, under a search and in groups, on the sections' grey; the chosen rule's page on
//! the right, its title and what it does over cards of rows (switches, numbers, menus, fields);
//! Cancelar and Adicionar regra under it.

use openexplorer_i18n::{Key, key, t};
use rune::{Anim, Color, Cursor, El, ScrollSpec, Spring, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit, ScrollBar, TextArea, TextInput};

use crate::icons;
use crate::rules_rename::{
    CYRILLIC_TRANSLIT, CaseMode, DATE_FORMATS, DEFAULT_LATIN_TRANSLIT, DeleteFrom, DeleteUntil, InsertWhere, MetaTagTarget, NumSystem, Occurrences, RearrangeSplit,
    RuleConfig, RuleEditorState, RuleKind, Side, StripWhere, TimeUnit, TranslitDir, UserInputMode,
};
use crate::rules_ui::{icon_btn, number_field, pick_meta_tag, render_meta_tags_modal};
use crate::rules_script::{self, SCRIPT_PRESETS};
use crate::ui::{self, Dropdown, OptChoice, acct_line, fold, opt_card, opt_divider, opt_group, opt_line, opt_nav_fill, opt_page_color};
use crate::{State, batch_rename::BatchRename};

/// The rules down the left, in groups.
const GROUPS: [(Key, &[RuleKind]); 4] = [
    (
        key!("rule_editor.text"),
        &[RuleKind::Insert, RuleKind::Delete, RuleKind::Remove, RuleKind::Replace, RuleKind::Strip, RuleKind::CleanUp, RuleKind::Case, RuleKind::Translit],
    ),
    (key!("rule_editor.group_parts_of_the_name"), &[RuleKind::Rearrange, RuleKind::Extension, RuleKind::ReformatDate]),
    (key!("rule_editor.group_numbering"), &[RuleKind::Serialize, RuleKind::Random, RuleKind::Padding]),
    (key!("rule_editor.group_advanced"), &[RuleKind::Regex, RuleKind::PascalScript, RuleKind::UserInput, RuleKind::Mapping]),
];

/// What a rule does, under its title.
fn about(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::Insert => t!("rule_editor.inserts_text_into_the_name_at"),
        RuleKind::Delete => t!("rule_editor.deletes_part_of_the_name_from"),
        RuleKind::Remove => t!("rule_editor.removes_text_from_the_name"),
        RuleKind::Replace => t!("rule_editor.replaces_text_with_other_text"),
        RuleKind::Rearrange => t!("rule_editor.splits_the_name_into_parts_and"),
        RuleKind::Extension => t!("rule_editor.changes_or_fixes_the_files_extension"),
        RuleKind::Strip => t!("rule_editor.strips_the_characters_of_the_groups"),
        RuleKind::Case => t!("rule_editor.changes_the_names_letters_to_upper"),
        RuleKind::Serialize => t!("rule_editor.numbers_the_files_in_the_lists"),
        RuleKind::Random => t!("rule_editor.inserts_a_random_string_of_characters"),
        RuleKind::Padding => t!("rule_editor.pads_numbers_and_text_to_a"),
        RuleKind::CleanUp => t!("rule_editor.tidies_the_names_brackets_separators_spaces"),
        RuleKind::Translit => t!("rule_editor.swaps_one_alphabets_letters_for_anothers"),
        RuleKind::ReformatDate => t!("rule_editor.finds_dates_in_the_name_and"),
        RuleKind::Regex => t!("rule_editor.finds_and_replaces_with_regular_expressions"),
        RuleKind::PascalScript => t!("rule_editor.renames_with_a_pascal_script"),
        RuleKind::UserInput => t!("rule_editor.uses_a_list_of_names_one"),
        RuleKind::Mapping => t!("rule_editor.swaps_names_from_a_table_current"),
    }
}

/// The window's title: Editar regra while a rule is edited.
pub fn editor_window_title(edit_index: Option<usize>) -> &'static str {
    if edit_index.is_some() { t!("rule_editor.edit_rule") } else { t!("rules_ui.add_rule_2") }
}

fn ed_mut(s: &mut State) -> &mut RuleEditorState {
    match &mut s.batch_rename {
        Some(b) => &mut b.rules.editor,
        None => unreachable!(),
    }
}

fn cfg(s: &mut State) -> &mut RuleConfig {
    &mut ed_mut(s).config
}

/// Flips a rule's `bool` field.
macro_rules! flip {
    ($variant:ident, $field:ident) => {
        |s: &mut State| {
            if let RuleConfig::$variant { $field, .. } = cfg(s) {
                *$field = !*$field;
            }
        }
    };
}

fn toggle_menu(s: &mut State, key: &'static str) {
    let e = ed_mut(s);
    e.menu = if e.menu == Some(key) { None } else { Some(key) };
}

fn close_menu(s: &mut State) {
    if let Some(b) = &mut s.batch_rename {
        b.rules.editor.menu = None;
    }
}

// ---------------------------------------------------------------------------------------------
// Rows of a card

/// A row: its name on the left, `control` on the right.
fn line(k: &Kit, key: &'static str, title: &str, control: El) -> El {
    row()
        .key(key)
        .w_full()
        .min_h(44.0)
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(text(title.to_string()).font(k.ty.text_small).color(k.c.text_base).wrap().grow(1.0).w(0.0).min_w(0.0))
        .child(control)
}

/// A row that turns something on or off; a press anywhere on it flips it.
fn sw_line(k: &Kit, key: &'static str, title: &str, on: bool, toggle: impl Fn(&mut State) + Clone + 'static) -> El {
    row()
        .key(key)
        .role("switch")
        .label(title.to_string())
        .checked(on)
        .w_full()
        .min_h(44.0)
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .hover(k.alpha(k.c.text_base, 0.025))
        .cursor(Cursor::Pointer)
        .on_press(toggle.clone())
        .child(text(title.to_string()).font(k.ty.text_small).color(k.c.text_base).wrap().grow(1.0).w(0.0).min_w(0.0))
        .child(ui::opt_switch(k, format!("sw-{key}"), title, on, toggle))
}

/// A number turned on by a switch: the number dims while it is off (setting it turns it on).
fn sw_num_line(k: &Kit, key: &'static str, title: &str, on: bool, toggle: impl Fn(&mut State) + Clone + 'static, number: El) -> El {
    row()
        .key(key)
        .w_full()
        .min_h(44.0)
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(text(title.to_string()).font(k.ty.text_small).color(k.c.text_base).wrap().grow(1.0).w(0.0).min_w(0.0))
        .child(ui::opt_switch(k, format!("sw-{key}"), title, on, toggle))
        .child(number.opacity(if on { 1.0 } else { 0.45 }))
}

/// A field turned on by a switch, the switch first: a set of characters, a fragment list.
fn sw_field_line(k: &Kit, key: &'static str, title: &str, on: bool, toggle: impl Fn(&mut State) + Clone + 'static, field: El) -> El {
    row()
        .key(key)
        .w_full()
        .min_h(44.0)
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(ui::opt_switch(k, format!("sw-{key}"), title, on, toggle))
        .child(text(title.to_string()).font(k.ty.text_small).color(k.c.text_base).w(140.0).shrink().min_w(0.0))
        .child(row().grow(1.0).w(0.0).min_w(0.0).opacity(if on { 1.0 } else { 0.55 }).child(field))
}

/// A field of the editor: one of its texts, `pick` saying which.
fn field(k: &Kit, label: &str, placeholder: &str, edit: &TextEdit, pick: fn(&mut RuleEditorState) -> &mut TextEdit) -> El {
    TextInput::new(edit).width(None).label(label).placeholder(placeholder).on_edit(move |s: &mut State| pick(ed_mut(s))).build(k)
}

/// [`field`] with a button by it that inserts a meta tag (a file's date, its tags) into it.
fn field_tagged(k: &Kit, label: &str, placeholder: &str, edit: &TextEdit, pick: fn(&mut RuleEditorState) -> &mut TextEdit, target: MetaTagTarget) -> El {
    row()
        .w_full()
        .gap(4.0)
        .center_y()
        .child(row().grow(1.0).w(0.0).min_w(0.0).child(field(k, label, placeholder, edit, pick)))
        .child(icon_btn(k, format!("meta-btn-{target:?}"), &icons::TAG, t!("rule_editor.insert_meta_tag"), true, false, move |s: &mut State| pick_meta_tag(s, target)))
}

/// One of the editor's number fields, in its slot.
#[allow(clippy::too_many_arguments)]
fn number(k: &Kit, key: &'static str, slot: usize, val: i64, min: i64, max: i64, edit: &TextEdit, on_set: impl Fn(&mut State, i64) + Copy + 'static) -> El {
    number_field(k, key, key, val, min, max, edit, move |s: &mut State| s.batch_rename.as_mut().map(|b| &mut b.rules.editor.nums[slot]), on_set)
}

/// A menu of a few choices on a row.
#[allow(clippy::too_many_arguments)]
fn menu_line<T: Copy + PartialEq + 'static>(
    k: &Kit,
    ed: &RuleEditorState,
    key: &'static str,
    title: &'static str,
    opts: &[(T, &'static str)],
    current: T,
    set: fn(&mut RuleConfig, T),
    menus: &mut Vec<El>,
) -> El {
    let choices = opts
        .iter()
        .enumerate()
        .map(|(i, &(v, name))| OptChoice::new(format!("{key}-{i}"), name, v == current, move |s: &mut State, _: &mut Tx| set(cfg(s), v)))
        .collect();
    let menu = Dropdown::new(key, title, ed.menu == Some(key), choices, move |s| toggle_menu(s, key), close_menu).build(k, menus);
    line(k, key, title, menu)
}

/// Where a number or text goes into the name, as Serializar and Aleatório offer it.
fn where_opts() -> [(InsertWhere, &'static str); 4] {
    [
        (InsertWhere::Prefix, t!("rules_ui.prefix")),
        (InsertWhere::Suffix, t!("rules_ui.suffix")),
        (InsertWhere::Position, t!("rule_editor.position")),
        (InsertWhere::ReplaceCurrent, t!("rule_editor.replace_the_current_name")),
    ]
}

/// A card of rows, a faint line between each two.
fn card(k: &Kit, key: &'static str, rows: Vec<El>) -> El {
    let mut c = opt_card(k, key);
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            c = c.child(opt_divider(k));
        }
        c = c.child(r);
    }
    c
}

/// A group: its label over its card, a note under it if any.
fn group(k: &Kit, label: &str, key: &'static str, rows: Vec<El>, note: Option<&str>) -> El {
    opt_group(k, Some(label), card(k, key, rows), note)
}

/// A list menu hanging from `anchor`, over the window, closing on a press outside.
fn list_menu(k: &Kit, anchor: &str, width: f32, items: Vec<El>, close: fn(&mut State), placement: rune_kit::Placement, layer: &mut Vec<El>) {
    let surf = ui::popup_surface(k, col().w(width).padding(5.0).gap(2.0).children(items)).modal(true, close);
    layer.push(rune_kit::popover::anchored(k, surf, anchor, placement, 4.0));
}

fn list_item(k: &Kit, label: &str, on_press: impl Fn(&mut State) + 'static) -> El {
    row()
        .role("option")
        .w_full()
        .h(30.0)
        .px(10.0)
        .center_y()
        .radius(7.0)
        .cursor(Cursor::Pointer)
        .hover_fill(k.alpha(k.c.text_base, 0.05))
        .on_press(on_press)
        .child(text(label.to_string()).font(k.ty.text_small).color(k.c.text_base))
}

// ---------------------------------------------------------------------------------------------
// The window

/// The independent, resizable Adicionar regra / Editar regra window.
pub fn rule_editor_window_view(s: &State, cx: &mut rune::Cx<State>) -> El {
    if s.is_placeholder {
        return el();
    }
    // Its hover is instant, as the window's own (`hover_motion_within` below).
    let k = ui::window_kit(s, cx, Anim::INSTANT);
    cx.caption_color(k.c.text_base);

    let default_br;
    let br = match &s.batch_rename {
        Some(br) => br.as_ref(),
        None => {
            default_br = BatchRename::placeholder();
            &default_br
        }
    };
    let ed = &br.rules.editor;
    let title = editor_window_title(ed.edit_index);
    let mut layer: Vec<El> = Vec::new();

    // Down the left, from the window's top: its title, the search, the rules in groups.
    let insets = cx.chrome_insets();
    let head = if insets.height > 0.0 {
        row()
            .key("rule-editor-titlebar-lead")
            .w_full()
            .h(insets.height)
            .pl(insets.leading + 8.0)
            .gap(8.0)
            .center_y()
            .window_drag()
            .child(icon(&icons::M_RENAME, 15.0).color(k.c.text_accent))
            .child(text(title).font(k.ty.text_small).color(k.c.text_base))
    } else {
        el()
    };
    let mut search = TextInput::new(&ed.search)
        .plain()
        .width(None)
        .height(28.0)
        .label(t!("rule_editor.search_rules"))
        .leading_icon(&icons::SEARCH)
        .placeholder(t!("rule_editor.search_rules"))
        .on_edit(|s: &mut State| &mut ed_mut(s).search);
    if !ed.search.text.is_empty() {
        search = search.clear_button().on_action(|s: &mut State, _: &mut Tx| {
            let e = ed_mut(s);
            e.search = TextEdit::new("");
            e.search.focused = true;
        });
    }
    let search = row()
        .key("rule-search")
        .w_full()
        .h(30.0)
        .pl(2.0)
        .center_y()
        .radius(k.radius.md)
        .fill(rune::oklch(if k.dark { 0.2002 } else { 0.9491 }, 0.0, 0.0))
        .border(1.0, rune::oklch(if k.dark { 0.2645 } else { 0.8234 }, 0.0, 0.0))
        .child(search.build(&k));

    let wanted = fold(ed.search.text.trim());
    let on_fill = k.alpha(k.c.text_base, if k.dark { 0.09 } else { 0.07 });
    // Clear of the scroll bar on the right, so the chosen rule's fill never runs under it.
    let mut list = col().key("rule-kinds-list").w_full().pl(6.0).pr(14.0).pb(10.0).gap(1.0);
    let mut any = false;
    for (group, kinds) in GROUPS {
        let found: Vec<RuleKind> = kinds.iter().copied().filter(|kind| wanted.is_empty() || fold(kind.label()).contains(&wanted)).collect();
        if found.is_empty() {
            continue;
        }
        any = true;
        list = list.child(row().w_full().px(10.0).pt(10.0).pb(3.0).child(text(openexplorer_i18n::text(group)).font(k.ty.text_xsmall).color(k.c.text_muted)));
        for kind in found {
            let active = ed.kind == kind;
            list = list.child(
                row()
                    .key(format!("rk-{kind:?}"))
                    .role("tab")
                    .label(kind.label())
                    .checked(active)
                    .focusable(true)
                    .focus_ring(2.0, 1.0, k.c.border_focus)
                    .w_full()
                    .h(28.0)
                    .px(10.0)
                    .center_y()
                    .radius(k.radius.md)
                    .instant_changes()
                    .transition_motion(Anim::INSTANT, Anim::INSTANT)
                    .cursor(Cursor::Pointer)
                    .fill(if active { on_fill } else { Color::TRANSPARENT })
                    .hover_fill(if active { on_fill } else { k.alpha(k.c.text_base, 0.05) })
                    .on_press(move |s: &mut State| {
                        if let Some(b) = &mut s.batch_rename {
                            b.rules.editor.switch_kind(kind);
                        }
                    })
                    .child(text(kind.label()).font(k.ty.text_small).color(if active { k.c.text_base } else { k.c.text_muted }).truncate().grow(1.0).w(0.0).min_w(0.0)),
            );
        }
    }
    if !any {
        list = list.child(row().w_full().px(10.0).py(8.0).child(text(t!("rule_editor.no_rule_found")).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0)));
    }
    let sidebar = col()
        .key("rule-sidebar")
        .w(210.0)
        .h_full()
        .fill(opt_nav_fill(&k))
        .border_sides([0.0, 1.0, 0.0, 0.0], opt_line(&k))
        .child(head)
        .child(col().w_full().px(8.0).pt(4.0).pb(4.0).child(search))
        .child(col().key("rule-kinds-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(list).scroll_bar_styled(ui::bar_style(&k)));

    // The page: the rule's title and what it does over its cards.
    let mut menus: Vec<El> = Vec::new();
    let page = ui::opt_page_about(&k, "rule-page", ed.kind.label(), about(ed.kind))
        .key(format!("rule-cfg-{:?}", ed.kind))
        .px(28.0)
        .pt(6.0)
        .pb(24.0)
        .motion(Spring::NONE)
        .instant_changes()
        .children(rule_page(&k, ed, &mut menus, &mut layer));
    let mut page_insets = insets;
    page_insets.leading = 0.0;
    let page_bar = rune_kit::WindowTitlebar::from_insets(page_insets).key("rule-editor-titlebar").fill(opt_page_color(&k)).build(&k);

    let submit = if ed.edit_index.is_some() {
        Button::new(t!("rule_editor.save_rule"))
    } else {
        Button::new(t!("rules_ui.add_rule_2")).icon(&icons::PLUS)
    };
    let footer = row()
        .key("rule-ed-actions")
        .w_full()
        .px(20.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], opt_line(&k))
        .child(el().grow(1.0))
        .child(Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(|s: &mut State| s.close_rule_editor()).build(&k).cursor(Cursor::Pointer))
        .child(
            submit
                .variant(ButtonVariant::Submit)
                .on_press(|s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.rules.commit_editor();
                    }
                    s.close_rule_editor();
                    s.notify_batch_rename();
                })
                .build(&k)
                .default_button()
                .cursor(Cursor::Pointer),
        );
    let right = col()
        .key("rule-config-panel")
        .grow(1.0)
        .w(0.0)
        .h_full()
        .min_w(0.0)
        .fill(opt_page_color(&k))
        .child(page_bar)
        .child(col().key("rule-page-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(page).scroll_bar_styled(ui::bar_style(&k)))
        .child(footer);

    // A menu open: a press anywhere else closes it and does nothing more.
    if ed.menu.is_some() {
        layer.push(rune_kit::scrim("rule-menu-scrim", close_menu));
    }
    layer.extend(menus);
    if let Some(target) = ed.meta_target {
        let (_, panel_border) = crate::rules_ui::panel_colors(&k);
        render_meta_tags_modal(&k, br, target, panel_border, &mut layer);
    }

    let root = row()
        .key("rule-editor-window")
        .w_full()
        .h_full()
        .fill(opt_page_color(&k))
        .motion(Spring::NONE)
        .instant_changes()
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .child(sidebar)
        .child(right);
    ui::window_root(root, layer, opt_page_color(&k))
}

// ---------------------------------------------------------------------------------------------
// The rules' pages

fn rule_page(k: &Kit, ed: &RuleEditorState, menus: &mut Vec<El>, layer: &mut Vec<El>) -> Vec<El> {
    let skip_ext = |key: &'static str, on: bool, toggle: fn(&mut State)| sw_line(k, key, t!("rules_ui.skip_extension"), on, toggle);
    let case_sensitive = t!("rule_editor.case_sensitive");
    let occurrences = [(Occurrences::All, t!("rules_meta.category_all")), (Occurrences::First, t!("rule_editor.first")), (Occurrences::Last, t!("rule_editor.last"))];
    match &ed.config {
        RuleConfig::Insert { where_mode, position, rtl, skip_ext: se, .. } => {
            let wm = *where_mode;
            let opts = [
                (InsertWhere::Prefix, t!("rules_ui.prefix")),
                (InsertWhere::Suffix, t!("rules_ui.suffix")),
                (InsertWhere::Position, t!("rule_editor.position")),
                (InsertWhere::AfterText, t!("rule_editor.after_text")),
                (InsertWhere::BeforeText, t!("rule_editor.before_text")),
                (InsertWhere::ReplaceCurrent, t!("rule_editor.replace_the_current_name")),
            ];
            let mut where_rows = vec![menu_line(k, ed, "ins-where", t!("rule_editor.where"), &opts, wm, |c, v| if let RuleConfig::Insert { where_mode, .. } = c { *where_mode = v }, menus)];
            match wm {
                InsertWhere::Position => {
                    where_rows.push(line(k, "ins-pos", t!("rule_editor.position"), number(k, "ins-pos-num", 0, *position as i64, 1, 999_999, &ed.nums[0], |s, v| {
                        if let RuleConfig::Insert { position, .. } = cfg(s) { *position = v as usize; }
                    })));
                    where_rows.push(sw_line(k, "ins-rtl", t!("rule_editor.right_to_left"), *rtl, flip!(Insert, rtl)));
                }
                InsertWhere::AfterText => where_rows.push(acct_line(k, "ins-after", t!("rule_editor.after_text"), field(k, t!("rule_editor.after_text"), "", &ed.edit_b, |e| &mut e.edit_b))),
                InsertWhere::BeforeText => where_rows.push(acct_line(k, "ins-before", t!("rule_editor.before_text"), field(k, t!("rule_editor.before_text"), "", &ed.edit_c, |e| &mut e.edit_c))),
                _ => {}
            }
            where_rows.push(skip_ext("ins-skipext", *se, flip!(Insert, skip_ext)));
            vec![
                group(k, t!("rule_editor.text"), "card-ins-text", vec![acct_line(k, "ins-text", t!("common.insert"), field_tagged(k, t!("common.insert"), t!("rules_ui.text_or_metatag"), &ed.edit_a, |e| &mut e.edit_a, MetaTagTarget::InsertText))], None),
                group(k, t!("rule_editor.where_to_insert"), "card-ins-where", where_rows, None),
            ]
        }
        RuleConfig::Delete { from_mode, from_pos, until_mode, until_count, delete_current, skip_ext: se, rtl, keep_delimiters, .. } => {
            let mut from = vec![menu_line(k, ed, "del-from", t!("rule_editor.start_at"), &[(DeleteFrom::Position, t!("rule_editor.position")), (DeleteFrom::Delimiter, t!("rules_ui.delimiter"))], *from_mode, |c, v| if let RuleConfig::Delete { from_mode, .. } = c { *from_mode = v }, menus)];
            match from_mode {
                DeleteFrom::Position => from.push(line(k, "del-fpos", t!("rule_editor.position"), number(k, "del-fp-n", 0, *from_pos as i64, 1, 999_999, &ed.nums[0], |s, v| {
                    if let RuleConfig::Delete { from_pos, .. } = cfg(s) { *from_pos = v as usize; }
                }))),
                DeleteFrom::Delimiter => from.push(acct_line(k, "del-fdel", t!("rules_ui.delimiter"), field(k, t!("rules_ui.delimiter"), "", &ed.edit_a, |e| &mut e.edit_a))),
            }
            let mut until = vec![menu_line(
                k,
                ed,
                "del-until",
                t!("rule_editor.end_at"),
                &[(DeleteUntil::Count, t!("rule_editor.a_count")), (DeleteUntil::UntilEnd, t!("rule_editor.the_end_of_the_name")), (DeleteUntil::Delimiter, t!("rule_editor.a_delimiter"))],
                *until_mode,
                |c, v| if let RuleConfig::Delete { until_mode, .. } = c { *until_mode = v },
                menus,
            )];
            match until_mode {
                DeleteUntil::Count => until.push(line(k, "del-ucnt", t!("rule_editor.number_of_characters"), number(k, "del-uc-n", 1, *until_count as i64, 1, 999_999, &ed.nums[1], |s, v| {
                    if let RuleConfig::Delete { until_count, .. } = cfg(s) { *until_count = v as usize; }
                }))),
                DeleteUntil::Delimiter => until.push(acct_line(k, "del-udel", t!("rules_ui.delimiter"), field(k, t!("rules_ui.delimiter"), "", &ed.edit_b, |e| &mut e.edit_b))),
                DeleteUntil::UntilEnd => {}
            }
            vec![
                group(k, t!("rule_editor.from"), "card-del-from", from, None),
                group(k, t!("rule_editor.until"), "card-del-until", until, None),
                group(
                    k,
                    t!("common.options"),
                    "card-del-opts",
                    vec![
                        sw_line(k, "del-cur", t!("rule_editor.delete_the_whole_current_name"), *delete_current, flip!(Delete, delete_current)),
                        skip_ext("del-se", *se, flip!(Delete, skip_ext)),
                        sw_line(k, "del-rtl", t!("rule_editor.right_to_left"), *rtl, flip!(Delete, rtl)),
                        sw_line(k, "del-kd", t!("rule_editor.keep_the_delimiters"), *keep_delimiters, flip!(Delete, keep_delimiters)),
                    ],
                    None,
                ),
            ]
        }
        RuleConfig::Remove { occurrences: occ, case_sensitive: cs, whole_words, skip_ext: se, wildcards, .. } => vec![
            group(k, t!("rule_editor.text"), "card-rem-text", vec![acct_line(k, "rem-text", t!("common.remove"), field_tagged(k, t!("common.remove"), "", &ed.edit_a, |e| &mut e.edit_a, MetaTagTarget::RemoveText))], None),
            group(
                k,
                t!("common.options"),
                "card-rem-opts",
                vec![
                    menu_line(k, ed, "rem-occ", t!("rule_editor.occurrences"), &occurrences, *occ, |c, v| if let RuleConfig::Remove { occurrences, .. } = c { *occurrences = v }, menus),
                    sw_line(k, "rem-cs", case_sensitive, *cs, flip!(Remove, case_sensitive)),
                    sw_line(k, "rem-ww", t!("rules_ui.whole_words_only"), *whole_words, flip!(Remove, whole_words)),
                    skip_ext("rem-se", *se, flip!(Remove, skip_ext)),
                    sw_line(k, "rem-wc", t!("rule_editor.use_wildcards"), *wildcards, flip!(Remove, wildcards)),
                ],
                None,
            ),
        ],
        RuleConfig::Replace { occurrences: occ, case_sensitive: cs, whole_words, skip_ext: se, wildcards, .. } => vec![
            group(
                k,
                t!("rule_editor.text"),
                "card-rep-text",
                vec![
                    acct_line(k, "rep-find", t!("rules_ui.find"), field(k, t!("rules_ui.find"), "", &ed.edit_a, |e| &mut e.edit_a)),
                    acct_line(k, "rep-with", t!("batch_rename.replace_with"), field_tagged(k, t!("batch_rename.replace_with"), "", &ed.edit_b, |e| &mut e.edit_b, MetaTagTarget::ReplaceWith)),
                ],
                None,
            ),
            group(
                k,
                t!("common.options"),
                "card-rep-opts",
                vec![
                    menu_line(k, ed, "rep-occ", t!("rule_editor.occurrences"), &occurrences, *occ, |c, v| if let RuleConfig::Replace { occurrences, .. } = c { *occurrences = v }, menus),
                    sw_line(k, "rep-cs", case_sensitive, *cs, flip!(Replace, case_sensitive)),
                    sw_line(k, "rep-ww", t!("rules_ui.whole_words_only"), *whole_words, flip!(Replace, whole_words)),
                    skip_ext("rep-se", *se, flip!(Replace, skip_ext)),
                    sw_line(k, "rep-wc", t!("rule_editor.use_wildcards_and_n"), *wildcards, flip!(Replace, wildcards)),
                ],
                None,
            ),
        ],
        RuleConfig::Rearrange { split_mode, skip_ext: se, rtl, .. } => {
            let (split_label, split_hint) = match split_mode {
                RearrangeSplit::Delimiters => (t!("rules_ui.delimiters"), t!("rule_editor.separate_several_with")),
                RearrangeSplit::Positions => (t!("rule_editor.positions"), "4, 8"),
                RearrangeSplit::ExactPattern => (t!("rule_editor.pattern"), " - "),
            };
            vec![
                group(
                    k,
                    t!("rule_editor.split"),
                    "card-rear-split",
                    vec![
                        menu_line(
                            k,
                            ed,
                            "rear-split",
                            t!("rule_editor.split_by"),
                            &[(RearrangeSplit::Delimiters, t!("rules_ui.delimiters")), (RearrangeSplit::Positions, t!("rule_editor.positions")), (RearrangeSplit::ExactPattern, t!("rules_ui.exact_pattern_of_delimiters"))],
                            *split_mode,
                            |c, v| if let RuleConfig::Rearrange { split_mode, .. } = c { *split_mode = v },
                            menus,
                        ),
                        acct_line(k, "rear-delims", split_label, field(k, split_label, split_hint, &ed.edit_a, |e| &mut e.edit_a)),
                    ],
                    None,
                ),
                group(
                    k,
                    t!("rule_editor.rebuild"),
                    "card-rear-build",
                    vec![
                        acct_line(k, "rear-pattern", t!("rules_ui.new_pattern"), field_tagged(k, t!("rules_ui.new_pattern"), "$2 - $1", &ed.edit_b, |e| &mut e.edit_b, MetaTagTarget::RearrangePattern)),
                        skip_ext("rear-se", *se, flip!(Rearrange, skip_ext)),
                        sw_line(k, "rear-rtl", t!("rule_editor.right_to_left"), *rtl, flip!(Rearrange, rtl)),
                    ],
                    Some(t!("rule_editor.use_1_n_for_the_parts")),
                ),
            ]
        }
        RuleConfig::Extension { set_new, append_original, detect_binary, remove_duplicates, dup_case_sensitive, .. } => vec![
            group(
                k,
                t!("rule_editor.new_extension"),
                "card-ext-new",
                vec![
                    sw_field_line(k, "ext-new", t!("rule_editor.change_to"), *set_new, flip!(Extension, set_new), field(k, t!("common.extension"), t!("rule_editor.mp4_no_dot"), &ed.edit_a, |e| &mut e.edit_a)),
                    sw_line(k, "ext-app", t!("rule_editor.append_to_the_original_name"), *append_original, flip!(Extension, append_original)),
                    sw_line(k, "ext-bin", t!("rule_editor.detect_from_the_content_binary_signature"), *detect_binary, flip!(Extension, detect_binary)),
                ],
                Some(t!("rule_editor.some_formats_share_a_signature_doc")),
            ),
            group(
                k,
                t!("rule_editor.duplicates"),
                "card-ext-dup",
                vec![
                    sw_line(k, "ext-rdup", t!("rules_ui.remove_duplicate_extensions"), *remove_duplicates, flip!(Extension, remove_duplicates)),
                    sw_line(k, "ext-dcs", case_sensitive, *dup_case_sensitive, flip!(Extension, dup_case_sensitive)),
                ],
                None,
            ),
        ],
        RuleConfig::Strip { english, digits, symbols, brackets, custom, unicode_range, where_mode, invert, case_sensitive: cs, skip_ext: se, .. } => vec![
            group(
                k,
                t!("rules_ui.characters"),
                "card-stp-sets",
                vec![
                    sw_field_line(k, "stp-en", t!("rule_editor.english"), *english, flip!(Strip, english), field(k, t!("rule_editor.english"), "", &ed.edit_a, |e| &mut e.edit_a)),
                    sw_field_line(k, "stp-dg", t!("rule_editor.digits"), *digits, flip!(Strip, digits), field(k, t!("rule_editor.digits"), "", &ed.edit_b, |e| &mut e.edit_b)),
                    sw_field_line(k, "stp-sy", t!("rules_ui.symbols"), *symbols, flip!(Strip, symbols), field(k, t!("rules_ui.symbols"), "", &ed.edit_c, |e| &mut e.edit_c)),
                    sw_field_line(k, "stp-bk", t!("rule_editor.brackets"), *brackets, flip!(Strip, brackets), field(k, t!("rule_editor.brackets"), "", &ed.edit_d, |e| &mut e.edit_d)),
                    sw_field_line(k, "stp-cu", t!("rule_editor.user_defined"), *custom, flip!(Strip, custom), field(k, t!("rule_editor.user_defined"), "", &ed.edit_e, |e| &mut e.edit_e)),
                    sw_field_line(k, "stp-ur", t!("rule_editor.unicode_range"), *unicode_range, flip!(Strip, unicode_range), field(k, t!("rule_editor.unicode_range"), "0400-04FF", &ed.edit_f, |e| &mut e.edit_f)),
                ],
                None,
            ),
            group(
                k,
                t!("rule_editor.where"),
                "card-stp-where",
                vec![
                    menu_line(
                        k,
                        ed,
                        "stp-where",
                        t!("rules_rename.strip"),
                        &[(StripWhere::Everywhere, t!("rules_ui.everywhere")), (StripWhere::Main, t!("rule_editor.at_the_start")), (StripWhere::Right, t!("rule_editor.at_the_end")), (StripWhere::Everything, t!("rule_editor.whole_name"))],
                        *where_mode,
                        |c, v| if let RuleConfig::Strip { where_mode, .. } = c { *where_mode = v },
                        menus,
                    ),
                    sw_line(k, "stp-inv", t!("rule_editor.strip_all_but_those_turned_on"), *invert, flip!(Strip, invert)),
                    sw_line(k, "stp-cs", case_sensitive, *cs, flip!(Strip, case_sensitive)),
                    skip_ext("stp-se", *se, flip!(Strip, skip_ext)),
                ],
                None,
            ),
        ],
        RuleConfig::Case { mode, preserve_case, skip_ext: se, force_fragments, ext_lower, ext_upper, .. } => {
            #[derive(Clone, Copy, PartialEq)]
            enum Ext {
                Keep,
                Lower,
                Upper,
            }
            let ext = if *ext_lower { Ext::Lower } else if *ext_upper { Ext::Upper } else { Ext::Keep };
            vec![
                group(
                    k,
                    t!("rule_editor.change"),
                    "card-cs-mode",
                    vec![
                        menu_line(
                            k,
                            ed,
                            "cs-mode",
                            t!("rule_editor.to"),
                            &[
                                (CaseMode::TitleCase, t!("common.capitalize_every_word")),
                                (CaseMode::Lower, t!("common.all_lower_case")),
                                (CaseMode::Upper, t!("common.all_upper_case")),
                                (CaseMode::Invert, t!("rule_editor.invert_case")),
                                (CaseMode::FirstLetter, t!("common.first_letter_capital")),
                                (CaseMode::Sentence, t!("common.sentence_case")),
                                (CaseMode::None, t!("rules_ui.none_of_the_above")),
                            ],
                            *mode,
                            |c, v| if let RuleConfig::Case { mode, .. } = c { *mode = v },
                            menus,
                        ),
                        sw_line(k, "cs-pc", t!("rule_editor.preserve_existing_case"), *preserve_case, flip!(Case, preserve_case)),
                        skip_ext("cs-se", *se, flip!(Case, skip_ext)),
                    ],
                    None,
                ),
                group(
                    k,
                    t!("rules_ui.fragments"),
                    "card-cs-frag",
                    vec![sw_field_line(k, "cs-ff", t!("rule_editor.force_these"), *force_fragments, flip!(Case, force_fragments), field(k, t!("rules_ui.fragments"), "CD, DVD, DJ", &ed.edit_a, |e| &mut e.edit_a))],
                    Some(t!("rule_editor.the_fragments_separated_by_commas_keep")),
                ),
                group(
                    k,
                    t!("common.extension"),
                    "card-cs-ext",
                    vec![menu_line(
                        k,
                        ed,
                        "cs-ext",
                        t!("common.extension"),
                        &[(Ext::Keep, t!("rule_editor.as_it_is")), (Ext::Lower, t!("rule_editor.always_lower_case")), (Ext::Upper, t!("rule_editor.always_upper_case"))],
                        ext,
                        |c, v| {
                            if let RuleConfig::Case { ext_lower, ext_upper, .. } = c {
                                *ext_lower = v == Ext::Lower;
                                *ext_upper = v == Ext::Upper;
                            }
                        },
                        menus,
                    )],
                    None,
                ),
            ]
        }
        RuleConfig::Serialize { start, repeat, step, reset_every_on, reset_every, reset_folder_change, reset_name_change, pad_zeros, pad_length, num_system, where_mode, position, skip_ext: se, .. } => {
            let systems: Vec<(NumSystem, &'static str)> = NumSystem::ALL.iter().map(|&n| (n, n.label())).collect();
            let mut count = vec![
                line(k, "ser-start", t!("rule_editor.start_at_2"), number(k, "ser-st", 0, *start, -999_999, 999_999, &ed.nums[0], |s, v| {
                    if let RuleConfig::Serialize { start, .. } = cfg(s) { *start = v; }
                })),
                line(k, "ser-step", t!("rule_editor.step"), number(k, "ser-stp", 2, *step, -999_999, 999_999, &ed.nums[2], |s, v| {
                    if let RuleConfig::Serialize { step, .. } = cfg(s) { *step = v; }
                })),
                line(k, "ser-repeat", t!("rule_editor.repeat_each_number"), number(k, "ser-rep", 1, *repeat as i64, 1, 999_999, &ed.nums[1], |s, v| {
                    if let RuleConfig::Serialize { repeat, .. } = cfg(s) { *repeat = v as u32; }
                })),
                menu_line(k, ed, "ser-sys", t!("rule_editor.numbering_system"), &systems, *num_system, |c, v| if let RuleConfig::Serialize { num_system, .. } = c { *num_system = v }, menus),
            ];
            if num_system.is_custom() {
                count.push(acct_line(k, "ser-symbols", t!("rules_ui.symbols"), field(k, t!("rules_ui.symbols"), "ABC", &ed.edit_a, |e| &mut e.edit_a)));
            }
            count.push(sw_num_line(k, "ser-pz", t!("rule_editor.pad_with_zeros_to"), *pad_zeros, flip!(Serialize, pad_zeros), number(k, "ser-pl", 4, *pad_length as i64, 1, 64, &ed.nums[4], |s, v| {
                if let RuleConfig::Serialize { pad_zeros, pad_length, .. } = cfg(s) {
                    *pad_zeros = true;
                    *pad_length = v as usize;
                }
            })));
            let mut place = vec![menu_line(k, ed, "ser-where", t!("rule_editor.where"), &where_opts(), *where_mode, |c, v| if let RuleConfig::Serialize { where_mode, .. } = c { *where_mode = v }, menus)];
            if *where_mode == InsertWhere::Position {
                place.push(line(k, "ser-pos", t!("rule_editor.position"), number(k, "ser-posn", 5, *position as i64, 1, 999_999, &ed.nums[5], |s, v| {
                    if let RuleConfig::Serialize { position, .. } = cfg(s) { *position = v as usize; }
                })));
            }
            place.push(skip_ext("ser-se", *se, flip!(Serialize, skip_ext)));
            vec![
                group(k, t!("rule_editor.count"), "card-ser-count", count, None),
                group(
                    k,
                    t!("rule_editor.restart_the_count"),
                    "card-ser-reset",
                    vec![
                        sw_num_line(k, "ser-re", t!("rule_editor.every_how_many_files"), *reset_every_on, flip!(Serialize, reset_every_on), number(k, "ser-ren", 3, *reset_every as i64, 1, 999_999, &ed.nums[3], |s, v| {
                            if let RuleConfig::Serialize { reset_every_on, reset_every, .. } = cfg(s) {
                                *reset_every_on = true;
                                *reset_every = v as u32;
                            }
                        })),
                        sw_line(k, "ser-rfc", t!("rule_editor.when_the_folder_changes"), *reset_folder_change, flip!(Serialize, reset_folder_change)),
                        sw_line(k, "ser-rnc", t!("rule_editor.when_the_name_changes"), *reset_name_change, flip!(Serialize, reset_name_change)),
                    ],
                    None,
                ),
                group(k, t!("rule_editor.where_to_insert"), "card-ser-where", place, None),
            ]
        }
        RuleConfig::Random { length, unique, digits, letters, custom, where_mode, position, skip_ext: se, .. } => {
            let mut place = vec![menu_line(k, ed, "rnd-where", t!("rule_editor.where"), &where_opts(), *where_mode, |c, v| if let RuleConfig::Random { where_mode, .. } = c { *where_mode = v }, menus)];
            if *where_mode == InsertWhere::Position {
                place.push(line(k, "rnd-pos", t!("rule_editor.position"), number(k, "rnd-posn", 1, *position as i64, 1, 999_999, &ed.nums[1], |s, v| {
                    if let RuleConfig::Random { position, .. } = cfg(s) { *position = v as usize; }
                })));
            }
            place.push(skip_ext("rnd-se", *se, flip!(Random, skip_ext)));
            vec![
                group(
                    k,
                    t!("rule_editor.string"),
                    "card-rnd-len",
                    vec![
                        line(k, "rnd-length", t!("rule_editor.length"), number(k, "rnd-len", 0, *length as i64, 1, 64, &ed.nums[0], |s, v| {
                            if let RuleConfig::Random { length, .. } = cfg(s) { *length = v as usize; }
                        })),
                        sw_line(k, "rnd-uq", t!("rules_ui.unique_if_possible"), *unique, flip!(Random, unique)),
                    ],
                    None,
                ),
                group(
                    k,
                    t!("rules_ui.characters"),
                    "card-rnd-chars",
                    vec![
                        sw_line(k, "rnd-dg", t!("rules_ui.digits_0_9"), *digits, flip!(Random, digits)),
                        sw_line(k, "rnd-lt", t!("rules_ui.letters_a_z"), *letters, flip!(Random, letters)),
                        sw_field_line(k, "rnd-cu", t!("rule_editor.user_defined"), *custom, flip!(Random, custom), field(k, t!("rules_ui.characters"), "", &ed.edit_a, |e| &mut e.edit_a)),
                    ],
                    None,
                ),
                group(k, t!("rule_editor.where_to_insert"), "card-rnd-where", place, None),
            ]
        }
        RuleConfig::Padding { pad_numbers, pad_numbers_len, strip_zeros, pad_text, pad_text_len, pad_text_side, skip_ext: se, .. } => vec![
            group(
                k,
                t!("rule_editor.numbers"),
                "card-pad-num",
                vec![
                    sw_num_line(k, "pad-pn", t!("rule_editor.pad_with_zeros_to_2"), *pad_numbers, flip!(Padding, pad_numbers), number(k, "pad-pnl", 0, *pad_numbers_len as i64, 1, 64, &ed.nums[0], |s, v| {
                        if let RuleConfig::Padding { pad_numbers, pad_numbers_len, .. } = cfg(s) {
                            *pad_numbers = true;
                            *pad_numbers_len = v as usize;
                        }
                    })),
                    sw_line(k, "pad-sz", t!("rule_editor.strip_leading_zeros"), *strip_zeros, flip!(Padding, strip_zeros)),
                ],
                None,
            ),
            group(
                k,
                t!("rule_editor.text"),
                "card-pad-text",
                vec![
                    sw_num_line(k, "pad-pt", t!("rule_editor.pad_to"), *pad_text, flip!(Padding, pad_text), number(k, "pad-ptl", 1, *pad_text_len as i64, 1, 64, &ed.nums[1], |s, v| {
                        if let RuleConfig::Padding { pad_text, pad_text_len, .. } = cfg(s) {
                            *pad_text = true;
                            *pad_text_len = v as usize;
                        }
                    })),
                    acct_line(k, "pad-chars", t!("rule_editor.with_the_characters"), field(k, t!("rules_ui.characters"), "0", &ed.edit_a, |e| &mut e.edit_a)),
                    menu_line(k, ed, "pad-side", t!("rule_editor.side"), &[(Side::Left, t!("common.left")), (Side::Right, t!("common.right"))], *pad_text_side, |c, v| if let RuleConfig::Padding { pad_text_side, .. } = c { *pad_text_side = v }, menus),
                ],
                None,
            ),
            group(k, t!("common.options"), "card-pad-opts", vec![skip_ext("pad-se", *se, flip!(Padding, skip_ext))], None),
        ],
        RuleConfig::CleanUp {
            strip_parens,
            strip_brackets,
            strip_braces,
            replace_dot,
            replace_comma,
            replace_underscore,
            replace_plus,
            replace_dash,
            replace_pct20,
            skip_versions,
            fix_spaces,
            normalize_unicode_spaces,
            strip_emoji,
            strip_accents,
            space_before_camel,
            prepare_sharepoint,
            skip_ext: se,
        } => vec![
            group(
                k,
                t!("rule_editor.strip_the_contents_of"),
                "card-cln-strip",
                vec![
                    sw_line(k, "cln-p", t!("rule_editor.parentheses"), *strip_parens, flip!(CleanUp, strip_parens)),
                    sw_line(k, "cln-b", t!("rule_editor.brackets_2"), *strip_brackets, flip!(CleanUp, strip_brackets)),
                    sw_line(k, "cln-br", t!("rule_editor.braces"), *strip_braces, flip!(CleanUp, strip_braces)),
                ],
                None,
            ),
            group(
                k,
                t!("rule_editor.replace_with_a_space"),
                "card-cln-space",
                vec![
                    sw_line(k, "cln-dot", t!("rule_editor.dot"), *replace_dot, flip!(CleanUp, replace_dot)),
                    sw_line(k, "cln-com", t!("rule_editor.comma"), *replace_comma, flip!(CleanUp, replace_comma)),
                    sw_line(k, "cln-und", t!("rule_editor.underscore"), *replace_underscore, flip!(CleanUp, replace_underscore)),
                    sw_line(k, "cln-pls", t!("rule_editor.plus"), *replace_plus, flip!(CleanUp, replace_plus)),
                    sw_line(k, "cln-dsh", t!("rule_editor.hyphen"), *replace_dash, flip!(CleanUp, replace_dash)),
                    sw_line(k, "cln-20", "%20", *replace_pct20, flip!(CleanUp, replace_pct20)),
                    sw_line(k, "cln-sv", t!("rule_editor.skip_numbers_like_version_1_2"), *skip_versions, flip!(CleanUp, skip_versions)),
                ],
                None,
            ),
            group(
                k,
                t!("rule_editor.spaces_and_letters"),
                "card-cln-text",
                vec![
                    sw_line(k, "cln-fs", t!("rule_editor.one_space_at_a_time_none"), *fix_spaces, flip!(CleanUp, fix_spaces)),
                    sw_line(k, "cln-nus", t!("rules_ui.normalize_unicode_spaces"), *normalize_unicode_spaces, flip!(CleanUp, normalize_unicode_spaces)),
                    sw_line(k, "cln-em", t!("rule_editor.remove_emoji"), *strip_emoji, flip!(CleanUp, strip_emoji)),
                    sw_line(k, "cln-ac", t!("rule_editor.remove_accents_and_other_marks"), *strip_accents, flip!(CleanUp, strip_accents)),
                    sw_line(k, "cln-cc", t!("rule_editor.space_before_capitals_camelcase"), *space_before_camel, flip!(CleanUp, space_before_camel)),
                    sw_line(k, "cln-sp", t!("rule_editor.prepare_for_sharepoint_includes_the_extension"), *prepare_sharepoint, flip!(CleanUp, prepare_sharepoint)),
                    skip_ext("cln-se", *se, flip!(CleanUp, skip_ext)),
                ],
                None,
            ),
        ],
        RuleConfig::Translit { direction, auto_case, skip_ext: se, .. } => {
            let presets = row()
                .gap(6.0)
                .child(Button::new(t!("rule_editor.latin_accents")).variant(ButtonVariant::Neutral).on_press(|s: &mut State| ed_mut(s).edit_a = TextEdit::new(DEFAULT_LATIN_TRANSLIT)).build(k).key("tr-lat").cursor(Cursor::Pointer))
                .child(Button::new(t!("rules_ui.cyrillic")).variant(ButtonVariant::Neutral).on_press(|s: &mut State| ed_mut(s).edit_a = TextEdit::new(CYRILLIC_TRANSLIT)).build(k).key("tr-cyr").cursor(Cursor::Pointer));
            let alphabet = TextArea::new(&ed.edit_a).width(None).rows(8).scroll_bar(true).return_inserts_newline(true).label(t!("rule_editor.alphabet")).on_edit(|s: &mut State| &mut ed_mut(s).edit_a).build(k);
            vec![
                opt_group(
                    k,
                    Some(t!("rule_editor.alphabet")),
                    opt_card(k, "card-tr-alpha").child(line(k, "tr-presets", t!("rule_editor.start_from"), presets)).child(opt_divider(k)).child(col().w_full().padding(12.0).child(alphabet)),
                    Some(t!("rule_editor.pairs_separated_by_such_as_a")),
                ),
                group(
                    k,
                    t!("common.options"),
                    "card-tr-opts",
                    vec![
                        menu_line(k, ed, "tr-dir", t!("rule_editor.direction"), &[(TranslitDir::Forward, t!("common.forward")), (TranslitDir::Backward, t!("common.backward"))], *direction, |c, v| if let RuleConfig::Translit { direction, .. } = c { *direction = v }, menus),
                        sw_line(k, "tr-ac", t!("rule_editor.adjust_upper_and_lower_case"), *auto_case, flip!(Translit, auto_case)),
                        skip_ext("tr-se", *se, flip!(Translit, skip_ext)),
                    ],
                    None,
                ),
            ]
        }
        RuleConfig::ReformatDate { whole_words, skip_ext: se, custom_short_months, custom_long_months, adjust_on, adjust_amount, adjust_unit, .. } => {
            let formats = |anchor: &'static str, toggle: fn(&mut State)| icon_btn(k, anchor.into(), &icons::CHEVRON_DOWN, t!("rule_editor.common_formats"), true, false, toggle);
            if ed.show_date_find_dd || ed.show_date_rep_dd {
                let find = ed.show_date_find_dd;
                let items = DATE_FORMATS
                    .iter()
                    .map(|&fmt| {
                        list_item(k, fmt, move |s: &mut State| {
                            let e = ed_mut(s);
                            if find {
                                e.edit_a = TextEdit::new(fmt);
                            } else {
                                e.edit_b = TextEdit::new(fmt);
                            }
                            e.show_date_find_dd = false;
                            e.show_date_rep_dd = false;
                        })
                    })
                    .collect();
                let close = |s: &mut State| {
                    let e = ed_mut(s);
                    e.show_date_find_dd = false;
                    e.show_date_rep_dd = false;
                };
                list_menu(k, if find { "dt-find-dd" } else { "dt-rep-dd" }, 200.0, items, close, rune_kit::Placement::BottomEnd, layer);
            }
            let units: Vec<(TimeUnit, &'static str)> = TimeUnit::ALL.iter().map(|&u| (u, u.label())).collect();
            let with_formats = |f: El, button: El| row().w_full().gap(4.0).center_y().child(row().grow(1.0).w(0.0).min_w(0.0).child(f)).child(button);
            vec![
                group(
                    k,
                    t!("rule_editor.formats"),
                    "card-dt-fmt",
                    vec![
                        acct_line(k, "dt-find", t!("rules_ui.find"), with_formats(field(k, t!("rules_ui.find_format"), "yyyy-mm-dd", &ed.edit_a, |e| &mut e.edit_a), formats("dt-find-dd", |s| {
                            let e = ed_mut(s);
                            e.show_date_find_dd = !e.show_date_find_dd;
                            e.show_date_rep_dd = false;
                        }))),
                        acct_line(k, "dt-rep", t!("rule_editor.convert_to"), with_formats(field(k, t!("rules_ui.new_format"), "dd-mm-yyyy", &ed.edit_b, |e| &mut e.edit_b), formats("dt-rep-dd", |s| {
                            let e = ed_mut(s);
                            e.show_date_rep_dd = !e.show_date_rep_dd;
                            e.show_date_find_dd = false;
                        }))),
                        sw_line(k, "dt-ww", t!("rules_ui.whole_words_only"), *whole_words, flip!(ReformatDate, whole_words)),
                        skip_ext("dt-se", *se, flip!(ReformatDate, skip_ext)),
                    ],
                    None,
                ),
                group(
                    k,
                    t!("rules_rename.months"),
                    "card-dt-months",
                    vec![
                        sw_field_line(k, "dt-csm", t!("rules_ui.short_months"), *custom_short_months, flip!(ReformatDate, custom_short_months), field(k, t!("rules_ui.short_months"), "jan, fev, mar…", &ed.edit_c, |e| &mut e.edit_c)),
                        sw_field_line(k, "dt-clm", t!("rule_editor.long_months"), *custom_long_months, flip!(ReformatDate, custom_long_months), field(k, t!("rule_editor.long_months"), "janeiro, fevereiro…", &ed.edit_d, |e| &mut e.edit_d)),
                    ],
                    None,
                ),
                group(
                    k,
                    t!("rule_editor.adjustment"),
                    "card-dt-adjust",
                    vec![
                        sw_num_line(k, "dt-adj", t!("rule_editor.adjust_the_time_by"), *adjust_on, flip!(ReformatDate, adjust_on), number(k, "dt-adjn", 0, *adjust_amount, -999_999, 999_999, &ed.nums[0], |s, v| {
                            if let RuleConfig::ReformatDate { adjust_on, adjust_amount, .. } = cfg(s) {
                                *adjust_on = true;
                                *adjust_amount = v;
                            }
                        })),
                        menu_line(k, ed, "dt-unit", t!("rule_editor.unit"), &units, *adjust_unit, |c, v| if let RuleConfig::ReformatDate { adjust_unit, .. } = c { *adjust_unit = v }, menus).opacity(if *adjust_on { 1.0 } else { 0.55 }),
                    ],
                    None,
                ),
            ]
        }
        RuleConfig::Regex { case_sensitive: cs, skip_ext: se, .. } => vec![
            group(
                k,
                t!("rules_ui.expression"),
                "card-rx",
                vec![
                    acct_line(k, "rx-pattern", t!("rules_ui.expression"), field_tagged(k, t!("rules_ui.expression"), r"^(.+) - (\d+)", &ed.edit_a, |e| &mut e.edit_a, MetaTagTarget::RegexPattern)),
                    acct_line(k, "rx-replace", t!("batch_rename.replace_with"), field(k, t!("batch_rename.replace_with"), "$2 - $1", &ed.edit_b, |e| &mut e.edit_b)),
                ],
                Some(t!("rule_editor.use_1_9_for_the_expressions")),
            ),
            group(k, t!("common.options"), "card-rx-opts", vec![sw_line(k, "rx-cs", case_sensitive, *cs, flip!(Regex, case_sensitive)), skip_ext("rx-se", *se, flip!(Regex, skip_ext))], None),
        ],
        RuleConfig::PascalScript { .. } => {
            if ed.show_scripts_menu {
                let items = SCRIPT_PRESETS
                    .iter()
                    .map(|&(name, code)| {
                        list_item(k, openexplorer_i18n::text(name), move |s: &mut State| {
                            let e = ed_mut(s);
                            e.edit_a = TextEdit::new(code);
                            e.show_scripts_menu = false;
                            e.script_status = None;
                        })
                    })
                    .collect();
                list_menu(k, "ps-scripts-btn", 260.0, items, |s| ed_mut(s).show_scripts_menu = false, rune_kit::Placement::BottomStart, layer);
            }
            let line_count = ed.edit_a.text.lines().count().max(1);
            let gutter = (1..=line_count).map(|n| format!("{n:>2}")).collect::<Vec<_>>().join("\n");
            let code = row()
                .w_full()
                .h(240.0)
                .child(col().w(34.0).h_full().py(8.0).px(4.0).border_sides([0.0, 1.0, 0.0, 0.0], k.alpha(k.c.text_base, 0.08)).child(text(gutter).font(k.ty.mono).color(k.c.text_faint)))
                .child(TextArea::new(&ed.edit_a).plain().width(None).rows(11).scroll_bar(true).return_inserts_newline(true).label("Script").on_edit(|s: &mut State| &mut ed_mut(s).edit_a).build(k).grow(1.0).w(0.0).h_full());
            let tools = row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    Button::new(t!("rule_editor.try_to_compile"))
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut State| {
                            let e = ed_mut(s);
                            e.script_status = Some(match rules_script::compile(&e.edit_a.text) {
                                Ok(_) => Ok(t!("rules_ui.compiled_successfully").into()),
                                Err(err) => Err(err),
                            });
                        })
                        .build(k)
                        .key("ps-compile-btn")
                        .cursor(Cursor::Pointer),
                )
                .child(
                    Button::new(t!("rule_editor.scripts"))
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut State| {
                            let e = ed_mut(s);
                            e.show_scripts_menu = !e.show_scripts_menu;
                        })
                        .build(k)
                        .key("ps-scripts-btn")
                        .cursor(Cursor::Pointer),
                )
                .child(icon_btn(k, format!("meta-btn-{:?}", MetaTagTarget::PascalScript), &icons::TAG, t!("rule_editor.insert_meta_tag"), true, false, |s: &mut State| pick_meta_tag(s, MetaTagTarget::PascalScript)))
                .child(el().grow(1.0))
                .child(
                    Button::new(t!("rules_ui.help"))
                        .variant(ButtonVariant::GhostMuted)
                        .on_press(|s: &mut State| {
                            let e = ed_mut(s);
                            e.show_help = !e.show_help;
                        })
                        .build(k)
                        .key("ps-help-btn")
                        .cursor(Cursor::Pointer),
                );
            let mut script = col().w_full().gap(10.0).child(opt_card(k, "card-ps").child(code)).child(tools);
            if let Some(st) = &ed.script_status {
                let (msg, ink) = match st {
                    Ok(m) => (m.clone(), k.c.success.fg),
                    Err(e) => (e.clone(), k.c.danger.fg),
                };
                script = script.child(text(msg).font(k.ty.text_xsmall).color(ink).wrap().w_full().min_w(0.0));
            }
            if ed.show_help {
                script = script.child(
                    text("Vars: FileName, FilePath, FileIndex · Fns: WideExtractBaseName, WideExtractFileExt, WideReplaceStr, WideUpperCase, WideLowerCase, WideCaseCapitalize, WideCopy, WideDelete, WideInsert, WidePos, WideLength, WideTrim, IntToStr, StrToInt, MetaTag(':Tag:')")
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_muted)
                        .wrap()
                        .w_full()
                        .min_w(0.0),
                );
            }
            vec![col().w_full().gap(8.0).child(row().w_full().px(2.0).child(text(t!("rule_editor.script")).font(k.ty.text_xsmall_medium).color(k.c.text_muted))).child(script)]
        }
        RuleConfig::UserInput { mode, skip_ext: se, trim_lines, skip_empty, .. } => {
            let names = TextArea::new(&ed.edit_a).width(None).rows(9).scroll_bar(true).return_inserts_newline(true).label(t!("rule_editor.new_names")).placeholder(t!("rule_editor.one_name_per_line")).on_edit(|s: &mut State| &mut ed_mut(s).edit_a).build(k);
            vec![
                opt_group(k, Some(t!("rule_editor.new_names_one_per_line")), opt_card(k, "card-ui-names").child(col().w_full().padding(12.0).child(names)), None),
                group(
                    k,
                    t!("rule_editor.how_to_use_them"),
                    "card-ui-opts",
                    vec![
                        menu_line(
                            k,
                            ed,
                            "ui-mode",
                            t!("rule_editor.use_each_line"),
                            &[(UserInputMode::Before, t!("rule_editor.before_the_current_name")), (UserInputMode::After, t!("rule_editor.after_the_current_name")), (UserInputMode::Replace, t!("rule_editor.instead_of_the_current_name"))],
                            *mode,
                            |c, v| if let RuleConfig::UserInput { mode, .. } = c { *mode = v },
                            menus,
                        ),
                        sw_line(k, "ui-tl", t!("rule_editor.trim_the_lines_spaces"), *trim_lines, flip!(UserInput, trim_lines)),
                        sw_line(k, "ui-sk", t!("rules_ui.skip_empty_lines"), *skip_empty, flip!(UserInput, skip_empty)),
                        skip_ext("ui-se", *se, flip!(UserInput, skip_ext)),
                    ],
                    None,
                ),
            ]
        }
        RuleConfig::Mapping { entries, allow_reuse, partial_match, inverse, case_sensitive: cs, skip_ext: se } => {
            let head = row()
                .w_full()
                .px(16.0)
                .py(8.0)
                .gap(8.0)
                .child(text(t!("rule_editor.current_name")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).grow(1.0).w(0.0))
                .child(text(t!("ui.new_name")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).grow(1.0).w(0.0))
                .child(el().w(26.0));
            let mut table = opt_card(k, "card-map").child(head);
            for (idx, (from, to)) in entries.iter().enumerate() {
                table = table.child(opt_divider(k)).child(
                    row()
                        .key(format!("map-row-{idx}"))
                        .w_full()
                        .min_h(36.0)
                        .px(16.0)
                        .gap(8.0)
                        .center_y()
                        .child(text(from.clone()).font(k.ty.text_small).color(k.c.text_base).truncate().grow(1.0).w(0.0))
                        .child(text(to.clone()).font(k.ty.text_small).color(k.c.text_accent).truncate().grow(1.0).w(0.0))
                        .child(icon_btn(k, format!("map-del-{idx}"), k.glyph.close, t!("rule_editor.remove_row"), true, true, move |s: &mut State| {
                            if let RuleConfig::Mapping { entries, .. } = cfg(s)
                                && idx < entries.len()
                            {
                                entries.remove(idx);
                            }
                        })),
                );
            }
            let add = |s: &mut State| {
                let e = ed_mut(s);
                let (a, b) = (e.map_key.text.clone(), e.map_val.text.clone());
                if !a.is_empty() || !b.is_empty() {
                    if let RuleConfig::Mapping { entries, .. } = &mut e.config {
                        entries.push((a, b));
                    }
                    e.map_key = TextEdit::new("");
                    e.map_val = TextEdit::new("");
                }
            };
            table = table.child(opt_divider(k)).child(
                row()
                    .key("map-add")
                    .w_full()
                    .px(16.0)
                    .py(8.0)
                    .gap(8.0)
                    .center_y()
                    .child(row().grow(1.0).w(0.0).min_w(0.0).child(TextInput::new(&ed.map_key).width(None).label(t!("rule_editor.current_name")).placeholder(t!("rule_editor.current_name")).on_edit(|s: &mut State| &mut ed_mut(s).map_key).build(k)))
                    .child(row().grow(1.0).w(0.0).min_w(0.0).child(TextInput::new(&ed.map_val).width(None).label(t!("ui.new_name")).placeholder(t!("ui.new_name")).on_edit(|s: &mut State| &mut ed_mut(s).map_val).on_submit(move |s: &mut State, _: &mut Tx| add(s)).build(k)))
                    .child(icon_btn(k, "map-add-row".into(), &icons::PLUS, t!("rule_editor.add_row"), true, false, add)),
            );
            let clear = Button::new(t!("rule_editor.clear_table"))
                .variant(ButtonVariant::GhostMuted)
                .disabled(entries.is_empty())
                .on_press(|s: &mut State| {
                    if let RuleConfig::Mapping { entries, .. } = cfg(s) {
                        entries.clear();
                    }
                })
                .build(k)
                .key("map-clear")
                .cursor(Cursor::Pointer);
            vec![
                col().w_full().gap(8.0).child(row().w_full().px(2.0).center_y().child(text(t!("rule_editor.table")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).grow(1.0)).child(clear)).child(table),
                group(
                    k,
                    t!("common.options"),
                    "card-map-opts",
                    vec![
                        sw_line(k, "map-ar", t!("rules_ui.allow_reuse"), *allow_reuse, flip!(Mapping, allow_reuse)),
                        sw_line(k, "map-pm", t!("rules_ui.partial_match"), *partial_match, flip!(Mapping, partial_match)),
                        sw_line(k, "map-inv", t!("rules_ui.inverse_mapping"), *inverse, flip!(Mapping, inverse)),
                        sw_line(k, "map-cs", case_sensitive, *cs, flip!(Mapping, case_sensitive)),
                        skip_ext("map-se", *se, flip!(Mapping, skip_ext)),
                    ],
                    None,
                ),
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_groups_hold_every_rule_once() {
        let mut listed: Vec<RuleKind> = GROUPS.iter().flat_map(|(_, kinds)| kinds.iter().copied()).collect();
        assert_eq!(listed.len(), RuleKind::ALL.len());
        listed.dedup();
        for kind in RuleKind::ALL {
            assert_eq!(listed.iter().filter(|&&k| k == kind).count(), 1, "{kind:?}");
        }
    }

    #[test]
    fn the_search_ignores_case_and_accents() {
        assert!(fold(RuleKind::Extension.label()).contains(&fold("EXTENSAO")) || fold(RuleKind::Extension.label()).contains(&fold("extension")));
        assert_eq!(fold("Maiúsculo/Minúsculo"), "maiusculo/minusculo");
    }

    /// In Transliterar's alphabet, one pair a line, Enter starts a new line and the editor stays
    /// open.
    #[test]
    fn enter_adds_a_line_to_the_alphabet() {
        use rune::{Key, KeyEvent, Mods};
        let mut s = crate::init();
        let mut br = crate::batch_rename::BatchRename::new(crate::model::Location::Local(std::path::PathBuf::from("C:/tmp")), Vec::new(), Vec::new());
        br.mode = crate::batch_rename::Mode::Rules;
        br.rules.editor = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Translit));
        s.batch_rename = Some(Box::new(br));
        let mut rt = rune::Runtime::new(s, rule_editor_window_view, (900.0, 620.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        let all = rt.elements();
        let r = all.iter().find(|e| !e.exiting && e.role == "textbox" && e.rect[3] > 60.0 && e.path.contains("/card-tr-alpha/")).expect("the alphabet").rect;
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            let edit = &mut s.batch_rename.as_mut().unwrap().rules.editor.edit_a;
            edit.set_caret(edit.text.len());
        });
        for key in [Key::Enter, Key::Text("b".into())] {
            rt.key(KeyEvent { key, mods: Mods::default() });
            rt.frame(1.0 / 60.0);
        }
        let text = rt.state.batch_rename.as_ref().unwrap().rules.editor.edit_a.text.clone();
        assert!(text.ends_with("\nb"), "{text:?}");
        assert!(!rt.state.rule_editor_dirty, "Enter closed the editor");
    }

    /// Onde, opened and set to Posição, shows the position and right to left; a switch row
    /// flips its setting; the search keeps only the rules it finds.
    #[test]
    fn the_editor_menus_switches_and_search_work() {
        let mut s = crate::init();
        let mut br = crate::batch_rename::BatchRename::new(crate::model::Location::Local(std::path::PathBuf::from("C:/tmp")), Vec::new(), Vec::new());
        br.mode = crate::batch_rename::Mode::Rules;
        br.rules.editor = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Insert));
        s.batch_rename = Some(Box::new(br));
        let mut rt = rune::Runtime::new(s, rule_editor_window_view, (900.0, 620.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        let click = |rt: &mut rune::Runtime<State>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        };
        let config = |rt: &mut rune::Runtime<State>| {
            let mut out = None;
            rt.update(|s, _| out = Some(s.batch_rename.as_ref().unwrap().rules.editor.config.clone()));
            out.unwrap()
        };
        assert!(rt.find("ins-pos-num").is_none());
        click(&mut rt, "ins-where-trigger");
        click(&mut rt, "ins-where-2");
        assert!(matches!(config(&mut rt), RuleConfig::Insert { where_mode: InsertWhere::Position, .. }));
        assert!(rt.find("ins-pos-num").is_some() && rt.find("ins-rtl").is_some());
        click(&mut rt, "ins-rtl");
        assert!(matches!(config(&mut rt), RuleConfig::Insert { rtl: true, .. }));
        // A menu open, a press elsewhere only closes it.
        click(&mut rt, "ins-where-trigger");
        click(&mut rt, "rk-Delete");
        let mut state = (RuleKind::Insert, Some(""));
        rt.update(|s, _| {
            let e = &s.batch_rename.as_ref().unwrap().rules.editor;
            state = (e.kind, e.menu);
        });
        assert_eq!(state, (RuleKind::Insert, None));
        // The search.
        rt.update(|s, _| s.batch_rename.as_mut().unwrap().rules.editor.search = TextEdit::new("extensao"));
        rt.frame(1.0 / 60.0);
        assert!(rt.find("rk-Extension").is_some());
        assert!(rt.find("rk-Delete").is_none());
    }
}
