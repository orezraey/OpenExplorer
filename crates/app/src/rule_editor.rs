//! The Adicionar regra / Editar regra window of Renomear › Regras, drawn as Opções: the rules
//! down the left, under a search and in groups, on the sections' grey; the chosen rule's page on
//! the right, its title and what it does over cards of rows (switches, numbers, menus, fields);
//! Cancelar and Adicionar regra under it.

use openexplorer_i18n::t;
use rune::{Anim, Color, Cursor, El, ScrollSpec, Spring, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit, ScrollBar, TextArea, TextInput};

use crate::icons;
use crate::rules_rename::{
    CYRILLIC_TRANSLIT, CaseMode, DATE_FORMATS, DEFAULT_LATIN_TRANSLIT, DeleteFrom, DeleteUntil, InsertWhere, MetaTagTarget, NumSystem, Occurrences, RearrangeSplit,
    RuleConfig, RuleEditorState, RuleKind, Side, StripWhere, TimeUnit, TranslitDir, UserInputMode,
};
use crate::rules_ui::{icon_btn, number_field, pick_meta_tag, render_meta_tags_modal};
use crate::rules_script::{self, SCRIPT_PRESETS};
use crate::ui::{self, Dropdown, OptChoice, acct_line, opt_card, opt_divider, opt_group, opt_line, opt_nav_fill, opt_page_color};
use crate::{State, batch_rename::BatchRename};

/// The rules down the left, in groups.
const GROUPS: [((&str, &str), &[RuleKind]); 4] = [
    (
        ("Texto", "Text"),
        &[RuleKind::Insert, RuleKind::Delete, RuleKind::Remove, RuleKind::Replace, RuleKind::Strip, RuleKind::CleanUp, RuleKind::Case, RuleKind::Translit],
    ),
    (("Partes do nome", "Parts of the name"), &[RuleKind::Rearrange, RuleKind::Extension, RuleKind::ReformatDate]),
    (("Numeração", "Numbering"), &[RuleKind::Serialize, RuleKind::Random, RuleKind::Padding]),
    (("Avançado", "Advanced"), &[RuleKind::Regex, RuleKind::PascalScript, RuleKind::UserInput, RuleKind::Mapping]),
];

/// What a rule does, under its title.
fn about(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::Insert => t("Insere um texto no nome: no começo, no fim ou numa posição.", "Inserts text into the name: at the start, at the end or at a position."),
        RuleKind::Delete => t("Apaga um trecho do nome, de uma posição ou delimitador até outro.", "Deletes part of the name, from a position or delimiter to another."),
        RuleKind::Remove => t("Remove um texto do nome.", "Removes text from the name."),
        RuleKind::Replace => t("Troca um texto por outro.", "Replaces text with other text."),
        RuleKind::Rearrange => t("Divide o nome em partes e monta de novo em outra ordem.", "Splits the name into parts and puts them back in another order."),
        RuleKind::Extension => t("Troca ou corrige a extensão do arquivo.", "Changes or fixes the file's extension."),
        RuleKind::Strip => t("Tira do nome os caracteres dos grupos ligados.", "Strips the characters of the groups turned on from the name."),
        RuleKind::Case => t("Muda as letras do nome para maiúsculas ou minúsculas.", "Changes the name's letters to upper or lower case."),
        RuleKind::Serialize => t("Numera os arquivos na ordem da lista.", "Numbers the files in the list's order."),
        RuleKind::Random => t("Insere uma sequência aleatória de caracteres.", "Inserts a random string of characters."),
        RuleKind::Padding => t("Completa números e textos até um comprimento.", "Pads numbers and text to a length."),
        RuleKind::CleanUp => t("Arruma parênteses, separadores, espaços e acentos do nome.", "Tidies the name's brackets, separators, spaces and accents."),
        RuleKind::Translit => t("Troca as letras de um alfabeto pelas de outro.", "Swaps one alphabet's letters for another's."),
        RuleKind::ReformatDate => t("Encontra datas no nome e escreve em outro formato.", "Finds dates in the name and writes them in another format."),
        RuleKind::Regex => t("Localiza e substitui usando expressões regulares.", "Finds and replaces with regular expressions."),
        RuleKind::PascalScript => t("Renomeia com um script em Pascal.", "Renames with a Pascal script."),
        RuleKind::UserInput => t("Usa uma lista de nomes, um por linha, na ordem dos arquivos.", "Uses a list of names, one per line, in the files' order."),
        RuleKind::Mapping => t("Troca nomes por uma tabela: nome atual e novo nome.", "Swaps names from a table: current name and new name."),
    }
}

/// The window's title: Editar regra while a rule is edited.
pub fn editor_window_title(edit_index: Option<usize>) -> &'static str {
    if edit_index.is_some() { t("Editar regra", "Edit rule") } else { t("Adicionar regra", "Add rule") }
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

/// Lowercase without accents, for the search.
fn fold(words: &str) -> String {
    words
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c => c,
        })
        .collect()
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
        .child(icon_btn(k, format!("meta-btn-{target:?}"), &icons::TAG, t("Inserir meta tag", "Insert meta tag"), true, false, move |s: &mut State| pick_meta_tag(s, target)))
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
        (InsertWhere::Prefix, t("Prefixo", "Prefix")),
        (InsertWhere::Suffix, t("Sufixo", "Suffix")),
        (InsertWhere::Position, t("Posição", "Position")),
        (InsertWhere::ReplaceCurrent, t("Substituir o nome atual", "Replace the current name")),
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
        .label(t("Pesquisar regras", "Search rules"))
        .leading_icon(&icons::SEARCH)
        .placeholder(t("Pesquisar regras", "Search rules"))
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
    for ((pt, en), kinds) in GROUPS {
        let found: Vec<RuleKind> = kinds.iter().copied().filter(|kind| wanted.is_empty() || fold(kind.label()).contains(&wanted)).collect();
        if found.is_empty() {
            continue;
        }
        any = true;
        list = list.child(row().w_full().px(10.0).pt(10.0).pb(3.0).child(text(t(pt, en)).font(k.ty.text_xsmall).color(k.c.text_muted)));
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
        list = list.child(row().w_full().px(10.0).py(8.0).child(text(t("Nenhuma regra encontrada.", "No rule found.")).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0)));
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
        Button::new(t("Salvar regra", "Save rule"))
    } else {
        Button::new(t("Adicionar regra", "Add rule")).icon(&icons::PLUS)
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
        .child(Button::new(t("Cancelar", "Cancel")).variant(ButtonVariant::Neutral).on_press(|s: &mut State| s.close_rule_editor()).build(&k).cursor(Cursor::Pointer))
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
    rune_kit::root(root, layer)
}

// ---------------------------------------------------------------------------------------------
// The rules' pages

fn rule_page(k: &Kit, ed: &RuleEditorState, menus: &mut Vec<El>, layer: &mut Vec<El>) -> Vec<El> {
    let skip_ext = |key: &'static str, on: bool, toggle: fn(&mut State)| sw_line(k, key, t("Ignorar extensão", "Skip extension"), on, toggle);
    let case_sensitive = t("Diferenciar maiúsculas e minúsculas", "Case sensitive");
    let occurrences = [(Occurrences::All, t("Todas", "All")), (Occurrences::First, t("Primeira", "First")), (Occurrences::Last, t("Última", "Last"))];
    match &ed.config {
        RuleConfig::Insert { where_mode, position, rtl, skip_ext: se, .. } => {
            let wm = *where_mode;
            let opts = [
                (InsertWhere::Prefix, t("Prefixo", "Prefix")),
                (InsertWhere::Suffix, t("Sufixo", "Suffix")),
                (InsertWhere::Position, t("Posição", "Position")),
                (InsertWhere::AfterText, t("Após o texto", "After text")),
                (InsertWhere::BeforeText, t("Antes do texto", "Before text")),
                (InsertWhere::ReplaceCurrent, t("Substituir o nome atual", "Replace the current name")),
            ];
            let mut where_rows = vec![menu_line(k, ed, "ins-where", t("Onde", "Where"), &opts, wm, |c, v| if let RuleConfig::Insert { where_mode, .. } = c { *where_mode = v }, menus)];
            match wm {
                InsertWhere::Position => {
                    where_rows.push(line(k, "ins-pos", t("Posição", "Position"), number(k, "ins-pos-num", 0, *position as i64, 1, 999_999, &ed.nums[0], |s, v| {
                        if let RuleConfig::Insert { position, .. } = cfg(s) { *position = v as usize; }
                    })));
                    where_rows.push(sw_line(k, "ins-rtl", t("Da direita para a esquerda", "Right to left"), *rtl, flip!(Insert, rtl)));
                }
                InsertWhere::AfterText => where_rows.push(acct_line(k, "ins-after", t("Após o texto", "After text"), field(k, t("Após o texto", "After text"), "", &ed.edit_b, |e| &mut e.edit_b))),
                InsertWhere::BeforeText => where_rows.push(acct_line(k, "ins-before", t("Antes do texto", "Before text"), field(k, t("Antes do texto", "Before text"), "", &ed.edit_c, |e| &mut e.edit_c))),
                _ => {}
            }
            where_rows.push(skip_ext("ins-skipext", *se, flip!(Insert, skip_ext)));
            vec![
                group(k, t("Texto", "Text"), "card-ins-text", vec![acct_line(k, "ins-text", t("Inserir", "Insert"), field_tagged(k, t("Inserir", "Insert"), t("Texto ou :MetaTag:", "Text or :MetaTag:"), &ed.edit_a, |e| &mut e.edit_a, MetaTagTarget::InsertText))], None),
                group(k, t("Onde inserir", "Where to insert"), "card-ins-where", where_rows, None),
            ]
        }
        RuleConfig::Delete { from_mode, from_pos, until_mode, until_count, delete_current, skip_ext: se, rtl, keep_delimiters, .. } => {
            let mut from = vec![menu_line(k, ed, "del-from", t("Começar em", "Start at"), &[(DeleteFrom::Position, t("Posição", "Position")), (DeleteFrom::Delimiter, t("Delimitador", "Delimiter"))], *from_mode, |c, v| if let RuleConfig::Delete { from_mode, .. } = c { *from_mode = v }, menus)];
            match from_mode {
                DeleteFrom::Position => from.push(line(k, "del-fpos", t("Posição", "Position"), number(k, "del-fp-n", 0, *from_pos as i64, 1, 999_999, &ed.nums[0], |s, v| {
                    if let RuleConfig::Delete { from_pos, .. } = cfg(s) { *from_pos = v as usize; }
                }))),
                DeleteFrom::Delimiter => from.push(acct_line(k, "del-fdel", t("Delimitador", "Delimiter"), field(k, t("Delimitador", "Delimiter"), "", &ed.edit_a, |e| &mut e.edit_a))),
            }
            let mut until = vec![menu_line(
                k,
                ed,
                "del-until",
                t("Terminar em", "End at"),
                &[(DeleteUntil::Count, t("Uma quantidade", "A count")), (DeleteUntil::UntilEnd, t("O fim do nome", "The end of the name")), (DeleteUntil::Delimiter, t("Um delimitador", "A delimiter"))],
                *until_mode,
                |c, v| if let RuleConfig::Delete { until_mode, .. } = c { *until_mode = v },
                menus,
            )];
            match until_mode {
                DeleteUntil::Count => until.push(line(k, "del-ucnt", t("Quantidade de caracteres", "Number of characters"), number(k, "del-uc-n", 1, *until_count as i64, 1, 999_999, &ed.nums[1], |s, v| {
                    if let RuleConfig::Delete { until_count, .. } = cfg(s) { *until_count = v as usize; }
                }))),
                DeleteUntil::Delimiter => until.push(acct_line(k, "del-udel", t("Delimitador", "Delimiter"), field(k, t("Delimitador", "Delimiter"), "", &ed.edit_b, |e| &mut e.edit_b))),
                DeleteUntil::UntilEnd => {}
            }
            vec![
                group(k, t("De", "From"), "card-del-from", from, None),
                group(k, t("Até", "Until"), "card-del-until", until, None),
                group(
                    k,
                    t("Opções", "Options"),
                    "card-del-opts",
                    vec![
                        sw_line(k, "del-cur", t("Excluir o nome atual inteiro", "Delete the whole current name"), *delete_current, flip!(Delete, delete_current)),
                        skip_ext("del-se", *se, flip!(Delete, skip_ext)),
                        sw_line(k, "del-rtl", t("Da direita para a esquerda", "Right to left"), *rtl, flip!(Delete, rtl)),
                        sw_line(k, "del-kd", t("Manter os delimitadores", "Keep the delimiters"), *keep_delimiters, flip!(Delete, keep_delimiters)),
                    ],
                    None,
                ),
            ]
        }
        RuleConfig::Remove { occurrences: occ, case_sensitive: cs, whole_words, skip_ext: se, wildcards, .. } => vec![
            group(k, t("Texto", "Text"), "card-rem-text", vec![acct_line(k, "rem-text", t("Remover", "Remove"), field_tagged(k, t("Remover", "Remove"), "", &ed.edit_a, |e| &mut e.edit_a, MetaTagTarget::RemoveText))], None),
            group(
                k,
                t("Opções", "Options"),
                "card-rem-opts",
                vec![
                    menu_line(k, ed, "rem-occ", t("Ocorrências", "Occurrences"), &occurrences, *occ, |c, v| if let RuleConfig::Remove { occurrences, .. } = c { *occurrences = v }, menus),
                    sw_line(k, "rem-cs", case_sensitive, *cs, flip!(Remove, case_sensitive)),
                    sw_line(k, "rem-ww", t("Somente palavras inteiras", "Whole words only"), *whole_words, flip!(Remove, whole_words)),
                    skip_ext("rem-se", *se, flip!(Remove, skip_ext)),
                    sw_line(k, "rem-wc", t("Usar curingas ( ? * [ ] )", "Use wildcards ( ? * [ ] )"), *wildcards, flip!(Remove, wildcards)),
                ],
                None,
            ),
        ],
        RuleConfig::Replace { occurrences: occ, case_sensitive: cs, whole_words, skip_ext: se, wildcards, .. } => vec![
            group(
                k,
                t("Texto", "Text"),
                "card-rep-text",
                vec![
                    acct_line(k, "rep-find", t("Localizar", "Find"), field(k, t("Localizar", "Find"), "", &ed.edit_a, |e| &mut e.edit_a)),
                    acct_line(k, "rep-with", t("Substituir por", "Replace with"), field_tagged(k, t("Substituir por", "Replace with"), "", &ed.edit_b, |e| &mut e.edit_b, MetaTagTarget::ReplaceWith)),
                ],
                None,
            ),
            group(
                k,
                t("Opções", "Options"),
                "card-rep-opts",
                vec![
                    menu_line(k, ed, "rep-occ", t("Ocorrências", "Occurrences"), &occurrences, *occ, |c, v| if let RuleConfig::Replace { occurrences, .. } = c { *occurrences = v }, menus),
                    sw_line(k, "rep-cs", case_sensitive, *cs, flip!(Replace, case_sensitive)),
                    sw_line(k, "rep-ww", t("Somente palavras inteiras", "Whole words only"), *whole_words, flip!(Replace, whole_words)),
                    skip_ext("rep-se", *se, flip!(Replace, skip_ext)),
                    sw_line(k, "rep-wc", t("Usar curingas ( ? * [ ] ) e $n", "Use wildcards ( ? * [ ] ) and $n"), *wildcards, flip!(Replace, wildcards)),
                ],
                None,
            ),
        ],
        RuleConfig::Rearrange { split_mode, skip_ext: se, rtl, .. } => {
            let (split_label, split_hint) = match split_mode {
                RearrangeSplit::Delimiters => (t("Delimitadores", "Delimiters"), t("separe vários com |", "separate several with |")),
                RearrangeSplit::Positions => (t("Posições", "Positions"), "4, 8"),
                RearrangeSplit::ExactPattern => (t("Padrão", "Pattern"), " - "),
            };
            vec![
                group(
                    k,
                    t("Dividir", "Split"),
                    "card-rear-split",
                    vec![
                        menu_line(
                            k,
                            ed,
                            "rear-split",
                            t("Dividir por", "Split by"),
                            &[(RearrangeSplit::Delimiters, t("Delimitadores", "Delimiters")), (RearrangeSplit::Positions, t("Posições", "Positions")), (RearrangeSplit::ExactPattern, t("Padrão exato de delimitadores", "Exact pattern of delimiters"))],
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
                    t("Montar", "Rebuild"),
                    "card-rear-build",
                    vec![
                        acct_line(k, "rear-pattern", t("Novo padrão", "New pattern"), field_tagged(k, t("Novo padrão", "New pattern"), "$2 - $1", &ed.edit_b, |e| &mut e.edit_b, MetaTagTarget::RearrangePattern)),
                        skip_ext("rear-se", *se, flip!(Rearrange, skip_ext)),
                        sw_line(k, "rear-rtl", t("Da direita para a esquerda", "Right to left"), *rtl, flip!(Rearrange, rtl)),
                    ],
                    Some(t("Use $1..$N para as partes, $-1..$-N a partir do fim e $0 para o nome original.", "Use $1..$N for the parts, $-1..$-N from the end and $0 for the original name.")),
                ),
            ]
        }
        RuleConfig::Extension { set_new, append_original, detect_binary, remove_duplicates, dup_case_sensitive, .. } => vec![
            group(
                k,
                t("Nova extensão", "New extension"),
                "card-ext-new",
                vec![
                    sw_field_line(k, "ext-new", t("Trocar por", "Change to"), *set_new, flip!(Extension, set_new), field(k, t("Extensão", "Extension"), t("mp4 (sem ponto)", "mp4 (no dot)"), &ed.edit_a, |e| &mut e.edit_a)),
                    sw_line(k, "ext-app", t("Acrescentar ao nome original", "Append to the original name"), *append_original, flip!(Extension, append_original)),
                    sw_line(k, "ext-bin", t("Detectar pelo conteúdo (assinatura binária)", "Detect from the content (binary signature)"), *detect_binary, flip!(Extension, detect_binary)),
                ],
                Some(t(
                    "Alguns formatos têm a mesma assinatura (doc, ppt e xls; zip e docx). Arquivos não reconhecidos ficam como estão.",
                    "Some formats share a signature (doc, ppt and xls; zip and docx). Files not recognized stay as they are.",
                )),
            ),
            group(
                k,
                t("Duplicadas", "Duplicates"),
                "card-ext-dup",
                vec![
                    sw_line(k, "ext-rdup", t("Remover extensões duplicadas", "Remove duplicate extensions"), *remove_duplicates, flip!(Extension, remove_duplicates)),
                    sw_line(k, "ext-dcs", case_sensitive, *dup_case_sensitive, flip!(Extension, dup_case_sensitive)),
                ],
                None,
            ),
        ],
        RuleConfig::Strip { english, digits, symbols, brackets, custom, unicode_range, where_mode, invert, case_sensitive: cs, skip_ext: se, .. } => vec![
            group(
                k,
                t("Caracteres", "Characters"),
                "card-stp-sets",
                vec![
                    sw_field_line(k, "stp-en", t("Inglês", "English"), *english, flip!(Strip, english), field(k, t("Inglês", "English"), "", &ed.edit_a, |e| &mut e.edit_a)),
                    sw_field_line(k, "stp-dg", t("Dígitos", "Digits"), *digits, flip!(Strip, digits), field(k, t("Dígitos", "Digits"), "", &ed.edit_b, |e| &mut e.edit_b)),
                    sw_field_line(k, "stp-sy", t("Símbolos", "Symbols"), *symbols, flip!(Strip, symbols), field(k, t("Símbolos", "Symbols"), "", &ed.edit_c, |e| &mut e.edit_c)),
                    sw_field_line(k, "stp-bk", t("Colchetes", "Brackets"), *brackets, flip!(Strip, brackets), field(k, t("Colchetes", "Brackets"), "", &ed.edit_d, |e| &mut e.edit_d)),
                    sw_field_line(k, "stp-cu", t("Definido pelo usuário", "User defined"), *custom, flip!(Strip, custom), field(k, t("Definido pelo usuário", "User defined"), "", &ed.edit_e, |e| &mut e.edit_e)),
                    sw_field_line(k, "stp-ur", t("Intervalo unicode", "Unicode range"), *unicode_range, flip!(Strip, unicode_range), field(k, t("Intervalo unicode", "Unicode range"), "0400-04FF", &ed.edit_f, |e| &mut e.edit_f)),
                ],
                None,
            ),
            group(
                k,
                t("Onde", "Where"),
                "card-stp-where",
                vec![
                    menu_line(
                        k,
                        ed,
                        "stp-where",
                        t("Retirar", "Strip"),
                        &[(StripWhere::Everywhere, t("Em todo lugar", "Everywhere")), (StripWhere::Main, t("No início", "At the start")), (StripWhere::Right, t("No fim", "At the end")), (StripWhere::Everything, t("Nome inteiro", "Whole name"))],
                        *where_mode,
                        |c, v| if let RuleConfig::Strip { where_mode, .. } = c { *where_mode = v },
                        menus,
                    ),
                    sw_line(k, "stp-inv", t("Retirar todos, menos os ligados", "Strip all but those turned on"), *invert, flip!(Strip, invert)),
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
                    t("Alterar", "Change"),
                    "card-cs-mode",
                    vec![
                        menu_line(
                            k,
                            ed,
                            "cs-mode",
                            t("Para", "To"),
                            &[
                                (CaseMode::TitleCase, t("Primeira Letra Da Palavra Em Maiúscula", "Capitalize Every Word")),
                                (CaseMode::Lower, t("tudo em minúsculo", "all lower case")),
                                (CaseMode::Upper, t("TUDO EM MAIÚSCULO", "ALL UPPER CASE")),
                                (CaseMode::Invert, t("iNVERTER mAIÚSCULAS", "iNVERT cASE")),
                                (CaseMode::FirstLetter, t("Primeira letra maiúscula", "First letter capital")),
                                (CaseMode::Sentence, t("Iniciar sentença em maiúsculas", "Sentence case")),
                                (CaseMode::None, t("(nenhum dos anteriores)", "(none of the above)")),
                            ],
                            *mode,
                            |c, v| if let RuleConfig::Case { mode, .. } = c { *mode = v },
                            menus,
                        ),
                        sw_line(k, "cs-pc", t("Preservar maiúsculas existentes", "Preserve existing case"), *preserve_case, flip!(Case, preserve_case)),
                        skip_ext("cs-se", *se, flip!(Case, skip_ext)),
                    ],
                    None,
                ),
                group(
                    k,
                    t("Fragmentos", "Fragments"),
                    "card-cs-frag",
                    vec![sw_field_line(k, "cs-ff", t("Forçar nestes", "Force these"), *force_fragments, flip!(Case, force_fragments), field(k, t("Fragmentos", "Fragments"), "CD, DVD, DJ", &ed.edit_a, |e| &mut e.edit_a))],
                    Some(t("Os fragmentos, separados por vírgula, ficam exatamente como digitados.", "The fragments, separated by commas, keep exactly the case typed.")),
                ),
                group(
                    k,
                    t("Extensão", "Extension"),
                    "card-cs-ext",
                    vec![menu_line(
                        k,
                        ed,
                        "cs-ext",
                        t("Extensão", "Extension"),
                        &[(Ext::Keep, t("Como está", "As it is")), (Ext::Lower, t("Sempre em minúsculo", "Always lower case")), (Ext::Upper, t("Sempre em maiúsculo", "Always upper case"))],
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
                line(k, "ser-start", t("Índice inicial", "Start at"), number(k, "ser-st", 0, *start, -999_999, 999_999, &ed.nums[0], |s, v| {
                    if let RuleConfig::Serialize { start, .. } = cfg(s) { *start = v; }
                })),
                line(k, "ser-step", t("Passo", "Step"), number(k, "ser-stp", 2, *step, -999_999, 999_999, &ed.nums[2], |s, v| {
                    if let RuleConfig::Serialize { step, .. } = cfg(s) { *step = v; }
                })),
                line(k, "ser-repeat", t("Repetir cada número", "Repeat each number"), number(k, "ser-rep", 1, *repeat as i64, 1, 999_999, &ed.nums[1], |s, v| {
                    if let RuleConfig::Serialize { repeat, .. } = cfg(s) { *repeat = v as u32; }
                })),
                menu_line(k, ed, "ser-sys", t("Sistema de numeração", "Numbering system"), &systems, *num_system, |c, v| if let RuleConfig::Serialize { num_system, .. } = c { *num_system = v }, menus),
            ];
            if num_system.is_custom() {
                count.push(acct_line(k, "ser-symbols", t("Símbolos", "Symbols"), field(k, t("Símbolos", "Symbols"), "ABC", &ed.edit_a, |e| &mut e.edit_a)));
            }
            count.push(sw_num_line(k, "ser-pz", t("Preencher com zeros até", "Pad with zeros to"), *pad_zeros, flip!(Serialize, pad_zeros), number(k, "ser-pl", 4, *pad_length as i64, 1, 64, &ed.nums[4], |s, v| {
                if let RuleConfig::Serialize { pad_zeros, pad_length, .. } = cfg(s) {
                    *pad_zeros = true;
                    *pad_length = v as usize;
                }
            })));
            let mut place = vec![menu_line(k, ed, "ser-where", t("Onde", "Where"), &where_opts(), *where_mode, |c, v| if let RuleConfig::Serialize { where_mode, .. } = c { *where_mode = v }, menus)];
            if *where_mode == InsertWhere::Position {
                place.push(line(k, "ser-pos", t("Posição", "Position"), number(k, "ser-posn", 5, *position as i64, 1, 999_999, &ed.nums[5], |s, v| {
                    if let RuleConfig::Serialize { position, .. } = cfg(s) { *position = v as usize; }
                })));
            }
            place.push(skip_ext("ser-se", *se, flip!(Serialize, skip_ext)));
            vec![
                group(k, t("Contagem", "Count"), "card-ser-count", count, None),
                group(
                    k,
                    t("Recomeçar a contagem", "Restart the count"),
                    "card-ser-reset",
                    vec![
                        sw_num_line(k, "ser-re", t("A cada quantos arquivos", "Every how many files"), *reset_every_on, flip!(Serialize, reset_every_on), number(k, "ser-ren", 3, *reset_every as i64, 1, 999_999, &ed.nums[3], |s, v| {
                            if let RuleConfig::Serialize { reset_every_on, reset_every, .. } = cfg(s) {
                                *reset_every_on = true;
                                *reset_every = v as u32;
                            }
                        })),
                        sw_line(k, "ser-rfc", t("Quando a pasta mudar", "When the folder changes"), *reset_folder_change, flip!(Serialize, reset_folder_change)),
                        sw_line(k, "ser-rnc", t("Quando o nome mudar", "When the name changes"), *reset_name_change, flip!(Serialize, reset_name_change)),
                    ],
                    None,
                ),
                group(k, t("Onde inserir", "Where to insert"), "card-ser-where", place, None),
            ]
        }
        RuleConfig::Random { length, unique, digits, letters, custom, where_mode, position, skip_ext: se, .. } => {
            let mut place = vec![menu_line(k, ed, "rnd-where", t("Onde", "Where"), &where_opts(), *where_mode, |c, v| if let RuleConfig::Random { where_mode, .. } = c { *where_mode = v }, menus)];
            if *where_mode == InsertWhere::Position {
                place.push(line(k, "rnd-pos", t("Posição", "Position"), number(k, "rnd-posn", 1, *position as i64, 1, 999_999, &ed.nums[1], |s, v| {
                    if let RuleConfig::Random { position, .. } = cfg(s) { *position = v as usize; }
                })));
            }
            place.push(skip_ext("rnd-se", *se, flip!(Random, skip_ext)));
            vec![
                group(
                    k,
                    t("Sequência", "String"),
                    "card-rnd-len",
                    vec![
                        line(k, "rnd-length", t("Comprimento", "Length"), number(k, "rnd-len", 0, *length as i64, 1, 64, &ed.nums[0], |s, v| {
                            if let RuleConfig::Random { length, .. } = cfg(s) { *length = v as usize; }
                        })),
                        sw_line(k, "rnd-uq", t("Único se possível", "Unique if possible"), *unique, flip!(Random, unique)),
                    ],
                    None,
                ),
                group(
                    k,
                    t("Caracteres", "Characters"),
                    "card-rnd-chars",
                    vec![
                        sw_line(k, "rnd-dg", t("Dígitos (0..9)", "Digits (0..9)"), *digits, flip!(Random, digits)),
                        sw_line(k, "rnd-lt", t("Letras (a..z)", "Letters (a..z)"), *letters, flip!(Random, letters)),
                        sw_field_line(k, "rnd-cu", t("Definido pelo usuário", "User defined"), *custom, flip!(Random, custom), field(k, t("Caracteres", "Characters"), "", &ed.edit_a, |e| &mut e.edit_a)),
                    ],
                    None,
                ),
                group(k, t("Onde inserir", "Where to insert"), "card-rnd-where", place, None),
            ]
        }
        RuleConfig::Padding { pad_numbers, pad_numbers_len, strip_zeros, pad_text, pad_text_len, pad_text_side, skip_ext: se, .. } => vec![
            group(
                k,
                t("Números", "Numbers"),
                "card-pad-num",
                vec![
                    sw_num_line(k, "pad-pn", t("Completar com zeros até", "Pad with zeros to"), *pad_numbers, flip!(Padding, pad_numbers), number(k, "pad-pnl", 0, *pad_numbers_len as i64, 1, 64, &ed.nums[0], |s, v| {
                        if let RuleConfig::Padding { pad_numbers, pad_numbers_len, .. } = cfg(s) {
                            *pad_numbers = true;
                            *pad_numbers_len = v as usize;
                        }
                    })),
                    sw_line(k, "pad-sz", t("Remover zeros à esquerda", "Strip leading zeros"), *strip_zeros, flip!(Padding, strip_zeros)),
                ],
                None,
            ),
            group(
                k,
                t("Texto", "Text"),
                "card-pad-text",
                vec![
                    sw_num_line(k, "pad-pt", t("Completar até", "Pad to"), *pad_text, flip!(Padding, pad_text), number(k, "pad-ptl", 1, *pad_text_len as i64, 1, 64, &ed.nums[1], |s, v| {
                        if let RuleConfig::Padding { pad_text, pad_text_len, .. } = cfg(s) {
                            *pad_text = true;
                            *pad_text_len = v as usize;
                        }
                    })),
                    acct_line(k, "pad-chars", t("Com os caracteres", "With the characters"), field(k, t("Caracteres", "Characters"), "0", &ed.edit_a, |e| &mut e.edit_a)),
                    menu_line(k, ed, "pad-side", t("Lado", "Side"), &[(Side::Left, t("Esquerda", "Left")), (Side::Right, t("Direita", "Right"))], *pad_text_side, |c, v| if let RuleConfig::Padding { pad_text_side, .. } = c { *pad_text_side = v }, menus),
                ],
                None,
            ),
            group(k, t("Opções", "Options"), "card-pad-opts", vec![skip_ext("pad-se", *se, flip!(Padding, skip_ext))], None),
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
                t("Retirar o conteúdo de", "Strip the contents of"),
                "card-cln-strip",
                vec![
                    sw_line(k, "cln-p", t("( )  Parênteses", "( )  Parentheses"), *strip_parens, flip!(CleanUp, strip_parens)),
                    sw_line(k, "cln-b", t("[ ]  Colchetes", "[ ]  Brackets"), *strip_brackets, flip!(CleanUp, strip_brackets)),
                    sw_line(k, "cln-br", t("{ }  Chaves", "{ }  Braces"), *strip_braces, flip!(CleanUp, strip_braces)),
                ],
                None,
            ),
            group(
                k,
                t("Trocar por espaço", "Replace with a space"),
                "card-cln-space",
                vec![
                    sw_line(k, "cln-dot", t(".  Ponto", ".  Dot"), *replace_dot, flip!(CleanUp, replace_dot)),
                    sw_line(k, "cln-com", t(",  Vírgula", ",  Comma"), *replace_comma, flip!(CleanUp, replace_comma)),
                    sw_line(k, "cln-und", t("_  Sublinhado", "_  Underscore"), *replace_underscore, flip!(CleanUp, replace_underscore)),
                    sw_line(k, "cln-pls", t("+  Mais", "+  Plus"), *replace_plus, flip!(CleanUp, replace_plus)),
                    sw_line(k, "cln-dsh", t("-  Hífen", "-  Hyphen"), *replace_dash, flip!(CleanUp, replace_dash)),
                    sw_line(k, "cln-20", "%20", *replace_pct20, flip!(CleanUp, replace_pct20)),
                    sw_line(k, "cln-sv", t("Ignorar números como versão 1.2.3.4", "Skip numbers like version 1.2.3.4"), *skip_versions, flip!(CleanUp, skip_versions)),
                ],
                None,
            ),
            group(
                k,
                t("Espaços e letras", "Spaces and letters"),
                "card-cln-text",
                vec![
                    sw_line(k, "cln-fs", t("Um espaço por vez, sem espaços nas pontas", "One space at a time, none at the ends"), *fix_spaces, flip!(CleanUp, fix_spaces)),
                    sw_line(k, "cln-nus", t("Normalizar espaços unicode", "Normalize unicode spaces"), *normalize_unicode_spaces, flip!(CleanUp, normalize_unicode_spaces)),
                    sw_line(k, "cln-em", t("Remover emojis", "Remove emoji"), *strip_emoji, flip!(CleanUp, strip_emoji)),
                    sw_line(k, "cln-ac", t("Remover acentos e outras marcas", "Remove accents and other marks"), *strip_accents, flip!(CleanUp, strip_accents)),
                    sw_line(k, "cln-cc", t("Espaço antes de maiúsculas (CamelCase)", "Space before capitals (CamelCase)"), *space_before_camel, flip!(CleanUp, space_before_camel)),
                    sw_line(k, "cln-sp", t("Preparar para o SharePoint (inclui a extensão)", "Prepare for SharePoint (includes the extension)"), *prepare_sharepoint, flip!(CleanUp, prepare_sharepoint)),
                    skip_ext("cln-se", *se, flip!(CleanUp, skip_ext)),
                ],
                None,
            ),
        ],
        RuleConfig::Translit { direction, auto_case, skip_ext: se, .. } => {
            let presets = row()
                .gap(6.0)
                .child(Button::new(t("Acentos latinos", "Latin accents")).variant(ButtonVariant::Neutral).on_press(|s: &mut State| ed_mut(s).edit_a = TextEdit::new(DEFAULT_LATIN_TRANSLIT)).build(k).key("tr-lat").cursor(Cursor::Pointer))
                .child(Button::new(t("Cirílico", "Cyrillic")).variant(ButtonVariant::Neutral).on_press(|s: &mut State| ed_mut(s).edit_a = TextEdit::new(CYRILLIC_TRANSLIT)).build(k).key("tr-cyr").cursor(Cursor::Pointer));
            let alphabet = TextArea::new(&ed.edit_a).width(None).rows(8).scroll_bar(true).label(t("Alfabeto", "Alphabet")).on_edit(|s: &mut State| &mut ed_mut(s).edit_a).build(k);
            vec![
                opt_group(
                    k,
                    Some(t("Alfabeto", "Alphabet")),
                    opt_card(k, "card-tr-alpha").child(line(k, "tr-presets", t("Começar com", "Start from"), presets)).child(opt_divider(k)).child(col().w_full().padding(12.0).child(alphabet)),
                    Some(t("Pares separados por '=', como á=a e ç=c.", "Pairs separated by '=', such as á=a and ç=c.")),
                ),
                group(
                    k,
                    t("Opções", "Options"),
                    "card-tr-opts",
                    vec![
                        menu_line(k, ed, "tr-dir", t("Direção", "Direction"), &[(TranslitDir::Forward, t("Avançar", "Forward")), (TranslitDir::Backward, t("Retroceder", "Backward"))], *direction, |c, v| if let RuleConfig::Translit { direction, .. } = c { *direction = v }, menus),
                        sw_line(k, "tr-ac", t("Ajustar maiúsculas e minúsculas", "Adjust upper and lower case"), *auto_case, flip!(Translit, auto_case)),
                        skip_ext("tr-se", *se, flip!(Translit, skip_ext)),
                    ],
                    None,
                ),
            ]
        }
        RuleConfig::ReformatDate { whole_words, skip_ext: se, custom_short_months, custom_long_months, adjust_on, adjust_amount, adjust_unit, .. } => {
            let formats = |anchor: &'static str, toggle: fn(&mut State)| icon_btn(k, anchor.into(), &icons::CHEVRON_DOWN, t("Formatos comuns", "Common formats"), true, false, toggle);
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
                    t("Formatos", "Formats"),
                    "card-dt-fmt",
                    vec![
                        acct_line(k, "dt-find", t("Localizar", "Find"), with_formats(field(k, t("Localizar formato", "Find format"), "yyyy-mm-dd", &ed.edit_a, |e| &mut e.edit_a), formats("dt-find-dd", |s| {
                            let e = ed_mut(s);
                            e.show_date_find_dd = !e.show_date_find_dd;
                            e.show_date_rep_dd = false;
                        }))),
                        acct_line(k, "dt-rep", t("Converter para", "Convert to"), with_formats(field(k, t("Novo formato", "New format"), "dd-mm-yyyy", &ed.edit_b, |e| &mut e.edit_b), formats("dt-rep-dd", |s| {
                            let e = ed_mut(s);
                            e.show_date_rep_dd = !e.show_date_rep_dd;
                            e.show_date_find_dd = false;
                        }))),
                        sw_line(k, "dt-ww", t("Somente palavras inteiras", "Whole words only"), *whole_words, flip!(ReformatDate, whole_words)),
                        skip_ext("dt-se", *se, flip!(ReformatDate, skip_ext)),
                    ],
                    None,
                ),
                group(
                    k,
                    t("Meses", "Months"),
                    "card-dt-months",
                    vec![
                        sw_field_line(k, "dt-csm", t("Meses curtos", "Short months"), *custom_short_months, flip!(ReformatDate, custom_short_months), field(k, t("Meses curtos", "Short months"), "jan, fev, mar…", &ed.edit_c, |e| &mut e.edit_c)),
                        sw_field_line(k, "dt-clm", t("Meses longos", "Long months"), *custom_long_months, flip!(ReformatDate, custom_long_months), field(k, t("Meses longos", "Long months"), "janeiro, fevereiro…", &ed.edit_d, |e| &mut e.edit_d)),
                    ],
                    None,
                ),
                group(
                    k,
                    t("Ajuste", "Adjustment"),
                    "card-dt-adjust",
                    vec![
                        sw_num_line(k, "dt-adj", t("Ajustar a hora em", "Adjust the time by"), *adjust_on, flip!(ReformatDate, adjust_on), number(k, "dt-adjn", 0, *adjust_amount, -999_999, 999_999, &ed.nums[0], |s, v| {
                            if let RuleConfig::ReformatDate { adjust_on, adjust_amount, .. } = cfg(s) {
                                *adjust_on = true;
                                *adjust_amount = v;
                            }
                        })),
                        menu_line(k, ed, "dt-unit", t("Unidade", "Unit"), &units, *adjust_unit, |c, v| if let RuleConfig::ReformatDate { adjust_unit, .. } = c { *adjust_unit = v }, menus).opacity(if *adjust_on { 1.0 } else { 0.55 }),
                    ],
                    None,
                ),
            ]
        }
        RuleConfig::Regex { case_sensitive: cs, skip_ext: se, .. } => vec![
            group(
                k,
                t("Expressão", "Expression"),
                "card-rx",
                vec![
                    acct_line(k, "rx-pattern", t("Expressão", "Expression"), field_tagged(k, t("Expressão", "Expression"), r"^(.+) - (\d+)", &ed.edit_a, |e| &mut e.edit_a, MetaTagTarget::RegexPattern)),
                    acct_line(k, "rx-replace", t("Substituir por", "Replace with"), field(k, t("Substituir por", "Replace with"), "$2 - $1", &ed.edit_b, |e| &mut e.edit_b)),
                ],
                Some(t("Use $1..$9 para os grupos da expressão.", "Use $1..$9 for the expression's groups.")),
            ),
            group(k, t("Opções", "Options"), "card-rx-opts", vec![sw_line(k, "rx-cs", case_sensitive, *cs, flip!(Regex, case_sensitive)), skip_ext("rx-se", *se, flip!(Regex, skip_ext))], None),
        ],
        RuleConfig::PascalScript { .. } => {
            if ed.show_scripts_menu {
                let items = SCRIPT_PRESETS
                    .iter()
                    .map(|&(pt, en, code)| {
                        list_item(k, t(pt, en), move |s: &mut State| {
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
                .child(TextArea::new(&ed.edit_a).plain().width(None).rows(11).scroll_bar(true).label("Script").on_edit(|s: &mut State| &mut ed_mut(s).edit_a).build(k).grow(1.0).w(0.0).h_full());
            let tools = row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    Button::new(t("Tentar compilar", "Try to compile"))
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut State| {
                            let e = ed_mut(s);
                            e.script_status = Some(match rules_script::compile(&e.edit_a.text) {
                                Ok(_) => Ok(t("Compilado com sucesso.", "Compiled successfully.").into()),
                                Err(err) => Err(err),
                            });
                        })
                        .build(k)
                        .key("ps-compile-btn")
                        .cursor(Cursor::Pointer),
                )
                .child(
                    Button::new(t("Scripts", "Scripts"))
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut State| {
                            let e = ed_mut(s);
                            e.show_scripts_menu = !e.show_scripts_menu;
                        })
                        .build(k)
                        .key("ps-scripts-btn")
                        .cursor(Cursor::Pointer),
                )
                .child(icon_btn(k, format!("meta-btn-{:?}", MetaTagTarget::PascalScript), &icons::TAG, t("Inserir meta tag", "Insert meta tag"), true, false, |s: &mut State| pick_meta_tag(s, MetaTagTarget::PascalScript)))
                .child(el().grow(1.0))
                .child(
                    Button::new(t("Ajuda", "Help"))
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
            vec![col().w_full().gap(8.0).child(row().w_full().px(2.0).child(text(t("Script", "Script")).font(k.ty.text_xsmall_medium).color(k.c.text_muted))).child(script)]
        }
        RuleConfig::UserInput { mode, skip_ext: se, trim_lines, skip_empty, .. } => {
            let names = TextArea::new(&ed.edit_a).width(None).rows(9).scroll_bar(true).label(t("Novos nomes", "New names")).placeholder(t("Um nome por linha", "One name per line")).on_edit(|s: &mut State| &mut ed_mut(s).edit_a).build(k);
            vec![
                opt_group(k, Some(t("Novos nomes, um por linha", "New names, one per line")), opt_card(k, "card-ui-names").child(col().w_full().padding(12.0).child(names)), None),
                group(
                    k,
                    t("Como usar", "How to use them"),
                    "card-ui-opts",
                    vec![
                        menu_line(
                            k,
                            ed,
                            "ui-mode",
                            t("Usar cada linha", "Use each line"),
                            &[(UserInputMode::Before, t("Antes do nome atual", "Before the current name")), (UserInputMode::After, t("Depois do nome atual", "After the current name")), (UserInputMode::Replace, t("No lugar do nome atual", "Instead of the current name"))],
                            *mode,
                            |c, v| if let RuleConfig::UserInput { mode, .. } = c { *mode = v },
                            menus,
                        ),
                        sw_line(k, "ui-tl", t("Aparar espaços das linhas", "Trim the lines' spaces"), *trim_lines, flip!(UserInput, trim_lines)),
                        sw_line(k, "ui-sk", t("Pular linhas vazias", "Skip empty lines"), *skip_empty, flip!(UserInput, skip_empty)),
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
                .child(text(t("Nome atual", "Current name")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).grow(1.0).w(0.0))
                .child(text(t("Novo nome", "New name")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).grow(1.0).w(0.0))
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
                        .child(icon_btn(k, format!("map-del-{idx}"), k.glyph.close, t("Remover linha", "Remove row"), true, true, move |s: &mut State| {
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
                    .child(row().grow(1.0).w(0.0).min_w(0.0).child(TextInput::new(&ed.map_key).width(None).label(t("Nome atual", "Current name")).placeholder(t("Nome atual", "Current name")).on_edit(|s: &mut State| &mut ed_mut(s).map_key).build(k)))
                    .child(row().grow(1.0).w(0.0).min_w(0.0).child(TextInput::new(&ed.map_val).width(None).label(t("Novo nome", "New name")).placeholder(t("Novo nome", "New name")).on_edit(|s: &mut State| &mut ed_mut(s).map_val).on_submit(move |s: &mut State, _: &mut Tx| add(s)).build(k)))
                    .child(icon_btn(k, "map-add-row".into(), &icons::PLUS, t("Adicionar linha", "Add row"), true, false, add)),
            );
            let clear = Button::new(t("Limpar tabela", "Clear table"))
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
                col().w_full().gap(8.0).child(row().w_full().px(2.0).center_y().child(text(t("Tabela", "Table")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).grow(1.0)).child(clear)).child(table),
                group(
                    k,
                    t("Opções", "Options"),
                    "card-map-opts",
                    vec![
                        sw_line(k, "map-ar", t("Permitir reutilização", "Allow reuse"), *allow_reuse, flip!(Mapping, allow_reuse)),
                        sw_line(k, "map-pm", t("Correspondência parcial", "Partial match"), *partial_match, flip!(Mapping, partial_match)),
                        sw_line(k, "map-inv", t("Mapeamento inverso", "Inverse mapping"), *inverse, flip!(Mapping, inverse)),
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
