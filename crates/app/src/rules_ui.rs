//! ReNamer-inspired UI for the "Regras (Avançado)" tab: rule stack, preview table with Estado /
//! Nome / Novo Nome / Erro, Adicionar/Editar Regra modal (all 18 rules), Meta Tags picker,
//! Presets manager, and step-by-step Analyzer.

use std::borrow::Cow;
use std::sync::Arc;

use openexplorer_i18n::{t, tr};
use rune::{Anim, Color, Cursor, El, GrowthSpec, ScrollSpec, Spring, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Dialog as Modal, MenuItem, ScrollBar, TextInput, context_menu};

use crate::batch_rename::{self, BatchRename, Preview, RowPreview};
use crate::icons;
use crate::model::format_bytes;
use crate::rules_meta::{self, META_TAGS, TagCategory};
use crate::rules_rename::{self, MetaTagTarget, RulePreset, RulesPopup};
use crate::{State, ui};

// ---------------------------------------------------------------------------------------------
// Small Reusable Controls (ReNamer-precise, instant response, dark/light aware)

pub(crate) fn instant_checkbox(k: &rune_kit::Kit, accent: Color, key: String, checked: bool, label: &str, on_press: impl Fn(&mut State) + 'static) -> El {
    let mut box_el = row()
        .size(15.0, 15.0)
        .center()
        .radius(3.0)
        .instant_changes()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .transition_motion(Anim::INSTANT, Anim::INSTANT);
    if checked {
        box_el = box_el
            .fill(accent)
            .border(1.5, accent)
            .child(icon(k.glyph.check, 10.0).color(Color::WHITE).instant_changes().transition_motion(Anim::INSTANT, Anim::INSTANT));
    } else {
        let off_fill = if k.dark { k.alpha(Color::WHITE, 0.06) } else { k.c.bg_base };
        let off_border = if k.dark { k.alpha(Color::WHITE, 0.38) } else { k.c.border_strong };
        box_el = box_el.fill(off_fill).border(1.5, off_border);
    }
    let mut r = row()
        .key(key)
        .role("checkbox")
        .shrink()
        .min_w(0.0)
        .gap(7.0)
        .py(1.5)
        .center_y()
        .instant_changes()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .transition_motion(Anim::INSTANT, Anim::INSTANT)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(box_el);
    if !label.is_empty() {
        r = r.child(
            text(label.to_string())
                .font(k.ty.text_small)
                .color(k.c.text_base)
                .shrink()
                .min_w(0.0)
                .wrap(),
        );
    }
    r
}

pub(crate) fn field_colors(k: &rune_kit::Kit, invalid: bool) -> (Color, Color) {
    let fill = if k.dark { rune::oklch(0.155, 0.0, 0.0) } else { k.c.bg_base };
    let border = if invalid {
        k.c.danger.fg
    } else if k.dark {
        k.alpha(Color::WHITE, 0.22)
    } else {
        k.c.border_strong
    };
    (fill, border)
}

/// The fill and border of the panels a window's parts sit in (the rule editor's list of rules
/// and its settings), and of the list of sections in Opções and Sincronizar › Opções.
pub(crate) fn panel_colors(k: &rune_kit::Kit) -> (Color, Color) {
    let fill = if k.dark { rune::oklch(0.198, 0.0, 0.0) } else { k.c.bg_base };
    let border = if k.dark { rune::oklch(0.285, 0.0, 0.0) } else { k.c.border_weak };
    (fill, border)
}

/// A whole number typed in a field, or stepped with − and + on either side of it, kept between
/// `min` and `max`. `text_of` reaches the field's text, which the caller keeps (`None` once what
/// holds it has closed); `on_set` takes each number the field gives. A number past the bounds is
/// taken as the nearest bound, and once the field loses focus its text shows the number taken;
/// text that is no number marks the field red and changes nothing. At a bound, the button past
/// it dims. The rule editor's numbers and Opções › Transferências use it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn number_field(
    k: &rune_kit::Kit,
    key: &str,
    label: &str,
    val: i64,
    min: i64,
    max: i64,
    edit: &TextEdit,
    text_of: impl for<'a> Fn(&'a mut State) -> Option<&'a mut TextEdit> + Copy + 'static,
    on_set: impl Fn(&mut State, i64) + Copy + 'static,
) -> El {
    let trimmed = edit.text.trim();
    let invalid = !trimmed.is_empty()
        && !(trimmed == "-" && min < 0)
        && trimmed.parse::<i64>().is_err();
    let shown = trimmed.parse::<i64>().unwrap_or(val);
    let btn = |suffix: &'static str, glyph: &'static rune::Icon, delta: i64| {
        let past = if delta < 0 { shown <= min } else { shown >= max };
        row()
            .key(format!("{key}-{suffix}"))
            .role("button")
            .label(if delta < 0 { t("Diminuir", "Decrease") } else { t("Aumentar", "Increase") })
            .w(22.0)
            .h_full()
            .center()
            .radius(5.0)
            .instant_changes()
            .transition_motion(Anim::INSTANT, Anim::INSTANT)
            .cursor(if past { Cursor::Default } else { Cursor::Pointer })
            .hover_fill(if past { Color::TRANSPARENT } else { k.alpha(k.c.text_base, 0.08) })
            .on_press(move |s: &mut State| {
                let Some(e) = text_of(s) else { return };
                let cur = e.text.trim().parse::<i64>().unwrap_or(val);
                let next = cur.saturating_add(delta).clamp(min, max);
                *e = TextEdit::new(next.to_string());
                on_set(s, next);
            })
            .child(icon(glyph, 14.0).color(if past { k.c.icon_faint } else { k.c.icon_base }))
    };
    // Rune's own field, so its text can be centred between the buttons.
    let field = rune::text_input(edit, k.ty.text_small)
        .single_line()
        .key(format!("{key}-input"))
        .label(label.to_string())
        .align(rune::Align::Center)
        .w_full()
        .min_w(0.0)
        .color(if invalid { k.c.danger.fg } else { k.c.text_base })
        .caret(k.c.text_base, k.selection())
        // The field is drawn only while its text is there to edit; were it not, a stray edit
        // lands in the main window's rename text, as the log filter's does.
        .on_edit(move |s: &mut State| if text_of(s).is_some() { text_of(s).unwrap() } else { &mut s.name_edit })
        .on_input_change(move |s: &mut State, _: &mut Tx| {
            if let Some(e) = text_of(s)
                && let Ok(parsed) = e.text.trim().parse::<i64>()
            {
                on_set(s, parsed.clamp(min, max));
            }
        })
        // Left with a number past the bounds, the field shows the one taken; left empty or
        // with no number, the one still in use.
        .on_focus_change(move |s: &mut State, focused, _: &mut Tx| {
            if !focused && let Some(e) = text_of(s) {
                let shown = e.text.trim().parse::<i64>().map_or(val, |n| n.clamp(min, max));
                if e.text != shown.to_string() {
                    *e = TextEdit::new(shown.to_string());
                }
            }
        });
    let border = if invalid { k.c.danger.fg } else { k.alpha(k.c.text_base, if k.dark { 0.12 } else { 0.10 }) };
    row()
        .key(key.to_string())
        .w(88.0)
        .h(28.0)
        .padding(2.0)
        .radius(7.0)
        .fill(k.alpha(k.c.text_base, if k.dark { 0.06 } else { 0.05 }))
        .border(1.0, border)
        .center_y()
        .child(btn("dn", &crate::icons::MINUS, -1))
        .child(row().grow(1.0).w(0.0).min_w(0.0).h_full().center_y().child(field))
        .child(btn("up", &crate::icons::PLUS, 1))
}

pub(crate) fn tool_btn(k: &rune_kit::Kit, key: &'static str, label: &str, enabled: bool, on_press: fn(&mut State)) -> El {
    let mut r = row()
        .key(key)
        .role("button")
        .h(28.0)
        .px(10.0)
        .gap(5.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(k.c.surface_raised)
        .border(1.0, k.c.border_weak);
    if enabled {
        r = r
            .hover_fill(k.c.hover)
            .cursor(Cursor::Pointer)
            .on_press(on_press)
            .child(text(label.to_string()).font(k.ty.text_xsmall_medium).color(k.c.text_base));
    } else {
        r = r.child(text(label.to_string()).font(k.ty.text_xsmall_medium).color(k.c.text_faint));
    }
    r
}

/// A small icon button that says what it does on hover: the files' tools and a rule's own.
/// `danger` draws it red (a removal); a button that can't act now dims.
pub(crate) fn icon_btn(k: &rune_kit::Kit, key: String, glyph: &'static rune::Icon, label: &str, enabled: bool, danger: bool, on_press: impl Fn(&mut State) + 'static) -> El {
    let ink = if !enabled {
        k.c.icon_faint
    } else if danger {
        k.c.danger.fg
    } else {
        k.c.icon_muted
    };
    let b = row()
        .key(key)
        .role("button")
        .label(label.to_string())
        .help(label.to_string())
        .size(26.0, 26.0)
        .center()
        .radius(7.0)
        .instant_changes()
        .transition_motion(Anim::INSTANT, Anim::INSTANT)
        .child(icon(glyph, 15.0).color(ink));
    if !enabled {
        return b;
    }
    b.focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .cursor(Cursor::Pointer)
        .hover_fill(if danger { k.alpha(k.c.danger.fg, if k.dark { 0.18 } else { 0.10 }) } else { k.alpha(k.c.text_base, 0.08) })
        .on_press(on_press)
}

/// Opens the Meta Tags picker for the field `target` of the rule editor.
pub(crate) fn pick_meta_tag(s: &mut State, target: MetaTagTarget) {
    if let Some(b) = &mut s.batch_rename {
        b.rules.editor.sync_edits_to_config();
        b.rules.tag_search = TextEdit::new("");
        b.rules.tag_selected = 0;
        b.rules.tag_cat_open = false;
        b.rules.editor.meta_target = Some(target);
    }
}

fn table_col_grip(
    k: &rune_kit::Kit,
    key: String,
    edge: f32,
    height: f32,
    on_drag: impl Fn(&mut State, &mut rune::Drag) + 'static,
) -> El {
    el().key(key)
        .role("separator")
        .label(t(
            "Arraste para mudar a largura da coluna; clique duas vezes para voltar ao padrão",
            "Drag to change column width; double-click to reset default",
        ))
        .absolute(edge - 4.0, 0.0)
        .w(8.0)
        .h(height)
        .cursor(Cursor::ResizeColumn)
        .hover(k.alpha(k.c.border_focus, 0.35))
        .on_drag(move |s: &mut State, d: &mut rune::Drag, _: &mut Tx| on_drag(s, d))
}

fn close_popup(s: &mut State) {
    if let Some(b) = &mut s.batch_rename {
        b.rules.popup = None;
        b.rules.tag_cat_open = false;
    }
}

fn close_window(s: &mut State) {
    s.close_batch_rename();
}

// ---------------------------------------------------------------------------------------------
// Main "Regras (Avançado)" Workspace

#[allow(clippy::too_many_arguments)]
pub fn rules_workspace(
    _s: &State,
    k: &rune_kit::Kit,
    br: &BatchRename,
    preview: &Preview,
    all_checked: bool,
    panel_bg: Color,
    panel_border: Color,
    accent_bg: Color,
    mode_tabs: El,
    layer: &mut Vec<El>,
) -> El {
    let rs = &br.rules;
    // Over the rules: how many there are, Predefinições and Adicionar regra. Each rule moves,
    // opens and goes from its own row.
    let rule_toolbar = row()
        .key("rules-toolbar")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(tr!("Regras · {}", "Rules · {}", rs.rules.len())).font(k.ty.text_xsmall_medium).color(k.c.text_muted))
        .child(el().grow(1.0))
        .child(
            rune_kit::Button::new(t("Predefinições", "Presets"))
                .icon(&icons::BOOKMARK)
                .variant(rune_kit::ButtonVariant::Neutral)
                .on_press(|s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.rules.popup = Some(RulesPopup::Presets);
                    }
                })
                .build(k)
                .cursor(Cursor::Pointer)
                .key("btn-rule-presets"),
        )
        .child(
            rune_kit::Button::new(t("Adicionar regra", "Add rule"))
                .icon(&icons::PLUS)
                .variant(rune_kit::ButtonVariant::Submit)
                .on_press(|s: &mut State| s.open_rule_editor(None))
                .build(k)
                .cursor(Cursor::Pointer)
                .key("btn-rule-add"),
        );

    let all_rules_enabled = !rs.rules.is_empty() && rs.rules.iter().all(|r| r.enabled);
    let cols = rs.col_widths;
    let header_h = 28.0;
    let mut header_row = row()
        .key("rules-stack-header")
        .w_full()
        .h(header_h)
        .sticky_top(0.0)
        .fill(k.c.surface_raised)
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border)
        .child(
            row()
                .w(cols[0])
                .h_full()
                .pl(10.0)
                .pr(8.0)
                .gap(8.0)
                .center_y()
                .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                .child(instant_checkbox(k, accent_bg, "rules-stack-toggle-all".into(), all_rules_enabled, "", move |s| {
                    if let Some(b) = &mut s.batch_rename {
                        b.rules.set_all_enabled(!all_rules_enabled);
                    }
                }))
                .child(text("#").font(k.ty.caption()).color(k.c.text_muted)),
        )
        .child(
            row()
                .w(cols[1])
                .h_full()
                .px(8.0)
                .center_y()
                .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                .child(text(t("Regra", "Rule")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).truncate()),
        )
        .child(
            row()
                .w(cols[2])
                .h_full()
                .px(8.0)
                .center_y()
                .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                .child(text(t("Instrução", "Instruction")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).truncate()),
        )
        .child(el().grow(1.0).min_w(78.0));

    for i in 0..3 {
        let edge: f32 = cols[..=i].iter().sum();
        header_row = header_row.child(table_col_grip(k, format!("rule-col-grip-{i}"), edge, header_h, move |s, d| {
            if let Some(b) = &mut s.batch_rename {
                let _ = ui::resize(
                    d,
                    d.dx,
                    &mut b.rules.col_widths[i],
                    rules_rename::DEFAULT_RULE_COLS[i],
                    |v| rules_rename::clamp_rule_col(i, v),
                );
            }
        }));
    }

    // Rule Stack area ("Clique aqui para adicionar regra" when empty)
    let stack_rows: El = if rs.rules.is_empty() {
        row()
            .key("rules-empty-click")
            .role("button")
            .w_full()
            .h(112.0)
            .center()
            .cursor(Cursor::Pointer)
            .hover_fill(k.c.hover)
            .on_press(|s: &mut State| {
                s.open_rule_editor(None);
            })
            .on_secondary_press(|s: &mut State, at: rune::PointerPress, _: &mut Tx| {
                if let Some(b) = &mut s.batch_rename {
                    b.rules.stack_menu = Some((None, at));
                }
            })
            .child(text(t("Clique aqui para adicionar regra", "Click here to add a rule")).font(k.ty.body_medium).color(k.c.text_muted))
    } else {
        let mut list = col().key("rules-stack-list").w_full();
        for (i, rule) in rs.rules.iter().enumerate() {
            let active = rs.all_selected || rs.selected == Some(i);
            let instr_el: El = if rule.comment.trim().is_empty() {
                text(rule.summary())
                    .font(k.ty.text_xsmall)
                    .color(if rule.enabled { k.c.text_muted } else { k.c.text_faint })
                    .w_full()
                    .min_w(0.0)
                    .truncate()
            } else {
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(rule.summary())
                            .font(k.ty.text_xsmall)
                            .color(if rule.enabled { k.c.text_muted } else { k.c.text_faint })
                            .shrink()
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(format!("// {}", rule.comment.trim()))
                            .font(k.ty.caption())
                            .color(k.c.text_accent)
                            .truncate(),
                    )
            };
            let mut r = row()
                .key(format!("rule-row-{i}"))
                .w_full()
                .h(30.0)
                .center_y()
                .cursor(Cursor::Pointer)
                .fill(if active { k.alpha(k.c.text_accent, if k.dark { 0.16 } else { 0.09 }) } else { Color::TRANSPARENT })
                .hover_fill(k.c.hover)
                // A click selects; two open the rule. (A click on the rule already selected opened
                // it, so the row just added couldn't be clicked without its editor coming up.)
                .on_press(move |s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.rules.selected = Some(i);
                        b.rules.all_selected = false;
                    }
                })
                .on_double_press(move |s: &mut State| s.open_rule_editor(Some(i)))
                // The row under the pointer shows its buttons, as the chosen one does.
                .on_hover_change(move |s: &mut State, inside, _: &mut Tx| {
                    if let Some(b) = &mut s.batch_rename {
                        if inside {
                            b.rules.hovered = Some(i);
                        } else if b.rules.hovered == Some(i) {
                            b.rules.hovered = None;
                        }
                    }
                })
                .on_secondary_press(move |s: &mut State, at: rune::PointerPress, _: &mut Tx| {
                    if let Some(b) = &mut s.batch_rename {
                        b.rules.selected = Some(i);
                        b.rules.all_selected = false;
                        b.rules.stack_menu = Some((Some(i), at));
                    }
                })
                .child(
                    row()
                        .w(cols[0])
                        .h_full()
                        .pl(10.0)
                        .pr(8.0)
                        .gap(8.0)
                        .center_y()
                        .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                        .child(instant_checkbox(k, accent_bg, format!("rule-en-{i}"), rule.enabled, "", move |s| {
                            if let Some(r) = s.batch_rename.as_mut().and_then(|b| b.rules.rules.get_mut(i)) {
                                r.enabled = !r.enabled;
                            }
                        }))
                        .child(text(format!("{}", i + 1)).font(k.ty.caption()).color(k.c.text_faint).truncate()),
                )
                .child(
                    row()
                        .w(cols[1])
                        .h_full()
                        .px(8.0)
                        .center_y()
                        .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                        .child(
                            text(rule.config.kind().label())
                                .font(k.ty.text_xsmall_medium)
                                .color(if rule.enabled { k.c.text_base } else { k.c.text_faint })
                                .w_full()
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(
                    row()
                        .w(cols[2])
                        .h_full()
                        .px(8.0)
                        .center_y()
                        .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                        .child(instr_el),
                )
                .child({
                    let last = rs.rules.len() - 1;
                    let shown = active || rs.hovered == Some(i);
                    let step = move |delta: isize| {
                        move |s: &mut State| {
                            if let Some(b) = &mut s.batch_rename {
                                b.rules.selected = Some(i);
                                b.rules.all_selected = false;
                                b.rules.move_selected(delta);
                            }
                        }
                    };
                    row()
                        .grow(1.0)
                        .min_w(118.0)
                        .pr(10.0)
                        .gap(2.0)
                        .justify_end()
                        .center_y()
                        // Seen on the row under the pointer and on the chosen one.
                        .opacity(if shown { 1.0 } else { 0.0 })
                        .child(icon_btn(k, format!("rule-up-{i}"), &icons::UP, t("Mover para cima", "Move up"), i > 0, false, step(-1)))
                        .child(icon_btn(k, format!("rule-dn-{i}"), &icons::DOWN, t("Mover para baixo", "Move down"), i < last, false, step(1)))
                        .child(icon_btn(k, format!("rule-edit-{i}"), &icons::M_RENAME, t("Editar", "Edit"), true, false, move |s: &mut State| {
                            s.open_rule_editor(Some(i));
                        }))
                        .child(icon_btn(k, format!("rule-del-{i}"), &icons::M_DELETE, t("Remover", "Remove"), true, true, move |s: &mut State| {
                            if let Some(b) = &mut s.batch_rename
                                && i < b.rules.rules.len()
                            {
                                b.rules.rules.remove(i);
                                b.rules.selected = if b.rules.rules.is_empty() { None } else { Some(i.min(b.rules.rules.len() - 1)) };
                                b.rules.all_selected = false;
                                b.rules.hovered = None;
                            }
                        }))
                });
            if i + 1 < rs.rules.len() {
                r = r.border_sides([0.0, 0.0, 1.0, 0.0], panel_border);
            }
            list = list.child(r);
        }
        list
    };

    let stack_menu_el = render_stack_context_menu(k, br, layer);

    let stack_table = col()
        .key("rules-stack-table")
        .w_full()
        .child(header_row)
        .child(stack_rows);

    let stack_viewport = col()
        .key("rules-stack-scroll")
        .w_full()
        .h(140.0)
        .min_h(0.0)
        .on_secondary_press(|s: &mut State, at: rune::PointerPress, _: &mut Tx| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.stack_menu = Some((None, at));
            }
        })
        .scroll_xy()
        .child(stack_table)
        .scroll_bar_styled(ui::bar_style(k).track_offset(header_h, 0.0));

    let stack_panel = col()
        .key("rules-stack-panel")
        .w_full()
        .radius(k.radius.md)
        .fill(panel_bg)
        .border(1.0, panel_border)
        .clip_soft(0.0)
        .child(stack_viewport)
        .child(stack_menu_el);

    let util_bar = shared_util_bar(
        k,
        br.items.len(),
        "btn-rules-analyze",
        !br.items.is_empty(),
        |s| {
            if let Some(b) = &mut s.batch_rename {
                let sample = b.items.first().map(|e| crate::model::shown(&e.name)).unwrap_or_default();
                b.rules.analyze_input = TextEdit::new(sample);
                b.rules.popup = Some(RulesPopup::Analyze);
            }
        },
        "btn-rules-export",
        "btn-rules-clear",
        t("Limpar regras", "Clear rules"),
        !rs.rules.is_empty(),
        |s| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.clear_all();
            }
        },
    );
    let preview_panel = shared_preview_panel(k, br, preview, all_checked, panel_bg, panel_border, accent_bg);
    let footer = shared_footer(k, br, preview, preview.can_submit(), None);

    if let Some(popup) = rs.popup {
        match popup {
            RulesPopup::Presets => render_presets_modal(k, br, panel_border, layer),
            RulesPopup::Analyze => render_analyze_modal(k, br, panel_border, layer),
            RulesPopup::Comment(idx) => render_comment_modal(k, br, idx, layer),
        }
    }

    col()
        .key("content")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(16.0)
        .pt(6.0)
        .pb(14.0)
        .gap(8.0)
        .motion(Spring::NONE)
        .instant_changes()
        .child(mode_tabs)
        .child(rule_toolbar)
        .child(stack_panel)
        .child(util_bar)
        .child(preview_panel)
        .child(footer)
}

pub(crate) fn copy_preview_to_clipboard(s: &mut State) {
    if let Some(b) = &s.batch_rename {
        let p = b.preview();
        let txt: String = p.rows.iter().map(|r| format!("{}\t{}", r.current, r.next)).collect::<Vec<_>>().join("\n");
        if let Ok(mut cb) = arboard::Clipboard::new() {
            let _ = cb.set_text(txt);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn shared_util_bar(
    k: &rune_kit::Kit,
    item_count: usize,
    analyze_key: &'static str,
    can_analyze: bool,
    on_analyze: fn(&mut State),
    export_key: &'static str,
    clear_key: &'static str,
    clear_label: &str,
    can_clear: bool,
    on_clear: fn(&mut State),
) -> El {
    row()
        .key("shared-util-bar")
        .w_full()
        .gap(8.0)
        .center_y()
        .gap(2.0)
        .child(text(tr!("Arquivos · {}", "Files · {}", item_count)).font(k.ty.text_xsmall_medium).color(k.c.text_muted))
        .child(el().grow(1.0))
        .child(icon_btn(k, analyze_key.to_string(), &icons::SCAN_SEARCH, t("Analisar", "Analyze"), can_analyze, false, on_analyze))
        .child(icon_btn(k, export_key.to_string(), &icons::M_COPY, t("Copiar prévia", "Copy preview"), item_count > 0, false, copy_preview_to_clipboard))
        .child(icon_btn(k, clear_key.to_string(), &icons::ERASER, clear_label, can_clear, false, on_clear))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn shared_preview_panel(
    k: &rune_kit::Kit,
    br: &BatchRename,
    preview: &Preview,
    all_checked: bool,
    panel_bg: Color,
    panel_border: Color,
    accent_bg: Color,
) -> El {
    let pcols = br.rules.preview_cols;
    let prev_hdr_h = 30.0;
    let mut table_header = row()
        .key("rules-preview-header")
        .w_full()
        .h(prev_hdr_h)
        .sticky_top(0.0)
        .fill(k.c.surface_raised)
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border)
        .child(
            row()
                .w(pcols[0])
                .h_full()
                .pl(10.0)
                .pr(8.0)
                .gap(8.0)
                .center_y()
                .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                .child(instant_checkbox(k, accent_bg, "rules-toggle-all".into(), all_checked, "", move |s| {
                    if let Some(b) = &mut s.batch_rename {
                        let next = !all_checked;
                        b.checked.iter_mut().for_each(|c| *c = next);
                    }
                }))
                .child(text(t("Estado", "State")).font(k.ty.caption()).color(k.c.text_muted).truncate()),
        )
        .child(
            row()
                .w(pcols[1])
                .h_full()
                .px(8.0)
                .center_y()
                .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                .child(text(t("Nome", "Name")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).truncate()),
        )
        .child(
            row()
                .w(pcols[2])
                .h_full()
                .px(8.0)
                .center_y()
                .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                .child(text(t("Novo Nome", "New Name")).font(k.ty.text_xsmall_medium).color(k.c.text_muted).truncate()),
        )
        .child(
            row()
                .w(pcols[3])
                .h_full()
                .px(8.0)
                .center_y()
                .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                .child(text(t("Erro", "Status")).font(k.ty.caption()).color(k.c.text_muted).truncate()),
        )
        .child(el().grow(1.0));

    for i in 0..4 {
        let edge: f32 = pcols[..=i].iter().sum();
        table_header = table_header.child(table_col_grip(k, format!("rule-prev-grip-{i}"), edge, prev_hdr_h, move |s, d| {
            if let Some(b) = &mut s.batch_rename {
                let _ = ui::resize(
                    d,
                    d.dx,
                    &mut b.rules.preview_cols[i],
                    rules_rename::DEFAULT_PREVIEW_COLS[i],
                    |v| rules_rename::clamp_preview_col(i, v),
                );
            }
        }));
    }

    // Only the rows in view are built: a batch can hold tens of thousands of files, and the
    // table is drawn again at every change (building them all took 3 s for 10,000).
    let total = br.items.len();
    let has_regex_err = preview.regex_error.is_some();
    let (kit, rows) = (k.clone(), preview.rows.clone());
    let rows_col = col()
        .key("rules-preview-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            total,
            PREVIEW_ROW_H,
            |s: &State, i| match s.batch_rename.as_ref().and_then(|b| b.items.get(i)) {
                Some(item) => Cow::Owned(preview_row_key(&item.id)),
                None => Cow::Owned(format!("rules-prev-{i}")),
            },
            move |s: &State, i| {
                // Rows are built after the view returns: for the batch these rows preview, or
                // there's nothing to draw.
                let (Some(br), Some(rp)) = (&s.batch_rename, rows.get(i)) else { return el() };
                let Some(item) = br.items.get(i) else { return el() };
                let on = br.checked.get(i).copied().unwrap_or(false);
                preview_row(&kit, rp, (i, &item.id), on, i + 1 < total, has_regex_err, pcols, panel_border, accent_bg)
            },
        )
        // The items of a batch never change: their keys are read once.
        .virtual_rows_version(br.serial);

    let preview_table = col()
        .key("rules-preview-table")
        .w_full()
        .child(table_header)
        .child(rows_col);

    col()
        .key("rules-preview-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .radius(k.radius.md)
        .fill(panel_bg)
        .border(1.0, panel_border)
        .clip_soft(0.0)
        .child(
            col()
                .key("rules-preview-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll_xy()
                .child(preview_table)
                .scroll_bar_styled(ui::bar_style(k).track_offset(prev_hdr_h, 0.0)),
        )
}

/// The key of the preview table's row for the item of this id: no other key of the window
/// starts as it does.
pub(crate) fn preview_row_key(id: &str) -> String {
    format!("prev:{id}")
}

/// How tall a row of the preview table is.
const PREVIEW_ROW_H: f32 = 28.0;

/// One row of the preview table: the item's checkbox, its name, its new name and what stops
/// it. `item` is where the item sits in the batch and its id; `divider` draws the line under it.
#[allow(clippy::too_many_arguments)]
fn preview_row(k: &rune_kit::Kit, rp: &RowPreview, item: (usize, &str), on: bool, divider: bool, has_regex_err: bool, pcols: [f32; 4], panel_border: Color, accent_bg: Color) -> El {
    let row_err: Option<&str> = rp.error.as_deref().or_else(|| if on && has_regex_err { Some(t("Regex inválida", "Invalid regex")) } else { None });
    let has_err = row_err.is_some();
    let is_changed = on && rp.changed;
    let arrow_col = if has_err {
        k.c.danger.fg
    } else if is_changed {
        k.c.success.fg
    } else {
        k.c.text_faint
    };
    let next_col = if has_err {
        k.c.danger.fg
    } else if is_changed {
        k.c.text_accent
    } else if on {
        k.c.text_base
    } else {
        k.c.text_faint
    };
    // A checked item left alone for a reason that isn't plain says it where an error would be.
    let status_label = row_err.or(rp.note.as_deref().filter(|_| on)).unwrap_or("OK");
    let status_col = if has_err { k.c.danger.fg } else { k.c.text_muted };
    let cell = |w: f32| row().w(w).h_full().px(8.0).center_y().border_sides([0.0, 1.0, 0.0, 0.0], panel_border);
    // The handler finds its item by id: a row can outlive the place it was built at.
    let (at, id) = (item.0, item.1.to_string());
    let toggle = move |s: &mut State| {
        let Some(b) = &mut s.batch_rename else { return };
        let here = b.items.get(at).is_some_and(|e| e.id == id);
        let found = if here { Some(at) } else { b.items.iter().position(|e| e.id == id) };
        if let Some(c) = found.and_then(|i| b.checked.get_mut(i)) {
            *c = !*c;
        }
    };
    let r = row()
        .w_full()
        .h(PREVIEW_ROW_H)
        .center_y()
        .hover_fill(k.c.hover)
        .child(
            row()
                .w(pcols[0])
                .h_full()
                .pl(10.0)
                .pr(8.0)
                .gap(8.0)
                .center_y()
                .border_sides([0.0, 1.0, 0.0, 0.0], panel_border)
                .child(instant_checkbox(k, accent_bg, format!("rules-chk-{}", item.1), on, "", toggle))
                .child(row().grow(1.0).center().child(text("→").font(k.ty.text_small_medium).color(arrow_col))),
        )
        .child(cell(pcols[1]).child(text(rp.current.clone()).font(k.ty.text_small).color(if on { k.c.text_base } else { k.c.text_faint }).w_full().min_w(0.0).truncate()))
        .child(cell(pcols[2]).child(text(rp.next.clone()).font(if is_changed { k.ty.text_small_medium } else { k.ty.text_small }).color(next_col).w_full().min_w(0.0).truncate()))
        .child(cell(pcols[3]).child(text(status_label.to_string()).font(k.ty.caption()).color(status_col).w_full().min_w(0.0).truncate()))
        .child(el().grow(1.0));
    if divider { r.border_sides([0.0, 0.0, 1.0, 0.0], panel_border) } else { r }
}

pub(crate) fn shared_footer(k: &rune_kit::Kit, br: &BatchRename, preview: &Preview, can_submit: bool, extra_error: Option<&str>) -> El {
    let total = br.items.len();
    let total_bytes: u64 = br.items.iter().filter_map(|e| e.size).sum();
    let count_text = if total_bytes > 0 {
        tr!("{} itens ({})", "{} items ({})", total, format_bytes(total_bytes))
    } else {
        tr!("{} itens", "{} items", total)
    };
    let submit_label = if preview.changed_count > 0 && can_submit {
        tr!("Renomear ({})", "Rename ({})", preview.changed_count)
    } else {
        t("Renomear", "Rename").into()
    };

    let warn_text: Option<String> = if let Some(err) = extra_error {
        Some(err.to_string())
    } else if preview.waiting {
        Some(t("Calculando meta tags…", "Computing meta tags…").into())
    } else if preview.error_count > 0 {
        Some(if preview.error_count == 1 {
            t("1 item com conflito ou nome inválido", "1 item has a conflict or invalid name").into()
        } else {
            tr!("{} itens com conflito ou nome inválido", "{} items have conflicts or invalid names", preview.error_count)
        })
    } else {
        None
    };

    let mut status_row = row().gap(8.0).center_y().grow(1.0).min_w(0.0).child(
        text(count_text).font(k.ty.text_xsmall).color(k.c.text_muted).shrink().min_w(0.0),
    );
    if let Some(w) = warn_text {
        status_row = status_row
            .child(text("·").font(k.ty.text_xsmall).color(k.c.text_faint))
            .child(text(w).font(k.ty.text_xsmall).color(k.c.danger.fg).grow(1.0).min_w(0.0).truncate());
    }

    row()
        .key("shared-footer")
        .w_full()
        .pt(2.0)
        .gap(8.0)
        .center_y()
        .child(status_row)
        .child(Button::new(t("Cancelar", "Cancel")).variant(ButtonVariant::Neutral).on_press(close_window).build(k).cursor(Cursor::Pointer))
        .child(
            Button::new(submit_label)
                .variant(ButtonVariant::Submit)
                .disabled(!can_submit)
                .on_press(batch_rename::submit)
                .build(k)
                .default_button()
                .cursor(Cursor::Pointer),
        )
}

// ---------------------------------------------------------------------------------------------
// Independent Window: Adicionar / Editar Regra (resizable, instant switching)

#[allow(clippy::too_many_arguments)]
pub(crate) fn field_box(
    k: &rune_kit::Kit,
    label: &str,
    placeholder: &str,
    leading_icon: Option<&'static rune::Icon>,
    invalid: bool,
    edit: &TextEdit,
    on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static,
    on_submit: Option<fn(&mut State, &mut Tx)>,
) -> El {
    let (fill, border) = field_colors(k, invalid);
    let mut r = row()
        .w_full()
        .h(30.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(fill)
        .border(1.0, border);
    if let Some(ic) = leading_icon {
        r = r.pl(9.0).child(icon(ic, 13.0).color(k.c.text_muted));
    }
    let mut input = TextInput::new(edit)
        .plain()
        .width(None)
        .height(28.0)
        .label(label)
        .placeholder(placeholder)
        .on_edit(on_edit);
    if let Some(sub) = on_submit {
        input = input.on_submit(sub);
    }
    r.child(input.build(k).grow(1.0).w(0.0).min_w(0.0))
}

fn text_box(
    k: &rune_kit::Kit,
    label: &str,
    placeholder: &str,
    edit: &TextEdit,
    on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static,
) -> El {
    let (fill, border) = field_colors(k, false);
    row()
        .w_full()
        .h(28.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(fill)
        .border(1.0, border)
        .child(
            TextInput::new(edit)
                .plain()
                .width(None)
                .height(26.0)
                .label(label)
                .placeholder(placeholder)
                .on_edit(on_edit)
                .build(k)
                .grow(1.0)
                .w(0.0)
                .min_w(0.0),
        )
}

// ---------------------------------------------------------------------------------------------
// Modal: Meta Tags Picker

pub(crate) fn render_meta_tags_modal(k: &rune_kit::Kit, br: &BatchRename, target: MetaTagTarget, panel_border: Color, layer: &mut Vec<El>) {
    let rs = &br.rules;
    let q = rs.tag_search.text.trim().to_lowercase();
    let filtered: Vec<&rules_meta::MetaTagDef> = META_TAGS
        .iter()
        .filter(|t| (rs.tag_cat == TagCategory::All || t.category == rs.tag_cat) && (q.is_empty() || t.name.to_lowercase().contains(&q) || t.description().to_lowercase().contains(&q)))
        .collect();
    let active_idx = rs.tag_selected.min(filtered.len().saturating_sub(1));
    let active_tag = filtered.get(active_idx).copied();

    let cat_trigger = row()
        .key("mt-cat-dd")
        .role("combobox")
        .w(150.0)
        .h(30.0)
        .px(10.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(k.c.surface_raised)
        .hover_fill(k.c.hover)
        .border(1.0, k.c.border_base)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut State| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.tag_cat_open = !b.rules.tag_cat_open;
            }
        })
        .child(text(rs.tag_cat.label()).font(k.ty.text_xsmall).color(k.c.text_base).grow(1.0).truncate())
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(k.c.text_muted));

    let search_in = TextInput::new(&rs.tag_search)
        .width(None)
        .label(t("Filtrar tags", "Filter tags"))
        .leading_icon(&icons::SEARCH)
        .placeholder(t("Filtrar Meta Tags…", "Filter Meta Tags…"))
        .on_edit(|s: &mut State| match &mut s.batch_rename {
            Some(b) => &mut b.rules.tag_search,
            None => &mut s.name_edit,
        })
        .build(k);

    let mut list = col().w_full().py(3.0).pl(3.0).pr(12.0).gap(1.0);
    for (idx, tag) in filtered.iter().enumerate() {
        let on = idx == active_idx;
        let name = tag.name;
        list = list.child(
            row()
                .key(format!("mt-item-{idx}"))
                .role("option")
                .w_full()
                .h(26.0)
                .px(10.0)
                .center_y()
                .radius(k.radius.sm)
                .instant_changes()
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .transition_motion(Anim::INSTANT, Anim::INSTANT)
                .cursor(Cursor::Pointer)
                .fill(if on { k.c.text_accent } else { Color::TRANSPARENT })
                .hover_fill(if on { k.c.text_accent } else { k.c.hover })
                .on_press(move |s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        if b.rules.tag_selected == idx {
                            b.rules.editor.insert_meta_tag(target, name);
                            b.rules.tag_cat_open = false;
                            b.rules.editor.meta_target = None;
                        } else {
                            b.rules.tag_selected = idx;
                        }
                    }
                })
                .child(text(name).font(k.ty.text_xsmall).color(if on { Color::WHITE } else { k.c.text_base }).truncate()),
        );
    }

    let left_list = col()
        .grow(1.0)
        .w(0.0)
        .h(300.0)
        .radius(k.radius.sm)
        .fill(k.c.bg_base)
        .border(1.0, panel_border)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list)
        .scroll_bar_styled(ui::bar_style(k));

    let desc_box = col()
        .w(210.0)
        .h(300.0)
        .padding(12.0)
        .gap(8.0)
        .radius(k.radius.sm)
        .fill(k.c.bg_base)
        .border(1.0, panel_border)
        .child(text(active_tag.map_or("", |t| t.name)).font(k.ty.text_small_medium).color(k.c.text_accent).wrap().w_full().min_w(0.0))
        .child(text(active_tag.map_or("", |t| t.description())).font(k.ty.text_xsmall).color(k.c.text_base).wrap().w_full().min_w(0.0))
        .child(el().grow(1.0))
        .child(
            text(if active_tag.is_some_and(|t| t.file_only) {
                t("Observação: funciona apenas para arquivos locais, não pastas.", "Note: works for local files only, not folders.")
            } else {
                ""
            })
            .font(k.ty.caption())
            .color(k.c.text_faint)
            .wrap()
            .w_full()
            .min_w(0.0),
        );

    let insert_name: Arc<str> = active_tag.map_or("", |t| t.name).into();
    let back_to_editor = |s: &mut State| {
        if let Some(b) = &mut s.batch_rename {
            b.rules.tag_cat_open = false;
            b.rules.editor.meta_target = None;
        }
    };

    let actions = row()
        .w_full()
        .pt(4.0)
        .gap(8.0)
        .justify_end()
        .child(Button::new(t("Voltar", "Back")).variant(ButtonVariant::Neutral).on_press(back_to_editor).build(k).cursor(Cursor::Pointer))
        .child(
            Button::new(t("Inserir", "Insert"))
                .variant(ButtonVariant::Submit)
                .disabled(active_tag.is_none())
                .on_press(move |s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.rules.editor.insert_meta_tag(target, &insert_name);
                        b.rules.tag_cat_open = false;
                        b.rules.editor.meta_target = None;
                    }
                })
                .build(k)
                .default_button()
                .cursor(Cursor::Pointer),
        );

    let body = col()
        .w_full()
        .px(16.0)
        .pb(16.0)
        .gap(10.0)
        .child(row().w_full().gap(8.0).child(cat_trigger).child(search_in.grow(1.0).w(0.0).min_w(0.0)))
        .child(row().w_full().gap(10.0).child(left_list).child(desc_box))
        .child(actions);

    Modal::new("rules-meta-tags", t("Meta Tags", "Meta Tags"))
        .open(true)
        .child(body)
        .width(560.0)
        .fit()
        .on_close(back_to_editor)
        .build(k, layer);

    if rs.tag_cat_open {
        let mut cats = col().w_full().py(4.0).pl(4.0).pr(12.0).gap(1.0);
        for cat in TagCategory::ALL {
            let act = rs.tag_cat == cat;
            cats = cats.child(
                row()
                    .role("option")
                    .w_full()
                    .h(26.0)
                    .px(8.0)
                    .center_y()
                    .radius(4.0)
                    .cursor(Cursor::Pointer)
                    .fill(if act { k.alpha(k.c.text_accent, 0.16) } else { Color::TRANSPARENT })
                    .hover_fill(k.c.hover)
                    .on_press(move |s: &mut State| {
                        if let Some(b) = &mut s.batch_rename {
                            b.rules.tag_cat = cat;
                            b.rules.tag_selected = 0;
                            b.rules.tag_cat_open = false;
                        }
                    })
                    .child(text(cat.label()).font(k.ty.text_xsmall).color(if act { k.c.text_accent } else { k.c.text_base })),
            );
        }
        let surf = col()
            .w(170.0)
            .max_h(260.0)
            .radius(6.0)
            .fill(k.c.bg_base)
            .border(1.0, k.c.border_base)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(cats)
            .scroll_bar_styled(ui::bar_style(k))
            .modal(true, |s: &mut State| {
                if let Some(b) = &mut s.batch_rename {
                    b.rules.tag_cat_open = false;
                }
            });
        layer.push(rune_kit::popover::anchored(k, surf, "mt-cat-dd", rune_kit::Placement::BottomStart, 4.0));
    }
}

// ---------------------------------------------------------------------------------------------
// Modal: Predefinições (Presets)

fn render_presets_modal(k: &rune_kit::Kit, br: &BatchRename, panel_border: Color, layer: &mut Vec<El>) {
    let rs = &br.rules;
    let builtins = rules_rename::builtin_presets();
    let mut list = col().w_full().pr(12.0).gap(4.0);

    list = list.child(text(t("Predefinições prontas:", "Built-in presets:")).font(k.ty.caption()).color(k.c.text_muted));
    for (idx, p) in builtins.into_iter().enumerate() {
        let rules = p.rules.clone();
        list = list.child(
            row()
                .key(format!("bp-{idx}"))
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(4.0)
                .fill(k.c.bg_base)
                .border(1.0, panel_border)
                .child(text(p.name).font(k.ty.text_xsmall_medium).color(k.c.text_base).grow(1.0).truncate())
                .child(text(tr!("{} regra(s)", "{} rule(s)", rules.len())).font(k.ty.caption()).color(k.c.text_faint))
                .child(
                    Button::new(t("Carregar", "Load"))
                        .variant(ButtonVariant::Neutral)
                        .on_press(move |s: &mut State| {
                            if let Some(b) = &mut s.batch_rename {
                                b.rules.rules = rules.clone();
                                b.rules.selected = (!b.rules.rules.is_empty()).then_some(0);
                                b.rules.popup = None;
                            }
                        })
                        .build(k)
                        .cursor(Cursor::Pointer),
                ),
        );
    }

    if !rs.presets.is_empty() {
        list = list.child(text(t("Salvas por você:", "Saved presets:")).font(k.ty.caption()).color(k.c.text_muted).pt(6.0));
        for (idx, p) in rs.presets.iter().enumerate() {
            let rules = p.rules.clone();
            list = list.child(
                row()
                    .key(format!("up-{idx}"))
                    .w_full()
                    .px(10.0)
                    .py(6.0)
                    .gap(8.0)
                    .center_y()
                    .radius(4.0)
                    .fill(k.c.bg_base)
                    .border(1.0, panel_border)
                    .child(text(p.name.clone()).font(k.ty.text_xsmall_medium).color(k.c.text_base).grow(1.0).truncate())
                    .child(
                        Button::new(t("Carregar", "Load"))
                            .variant(ButtonVariant::Neutral)
                            .on_press(move |s: &mut State| {
                                if let Some(b) = &mut s.batch_rename {
                                    b.rules.rules = rules.clone();
                                    b.rules.selected = (!b.rules.rules.is_empty()).then_some(0);
                                    b.rules.popup = None;
                                }
                            })
                            .build(k)
                            .cursor(Cursor::Pointer),
                    )
                    .child(
                        Button::new("×")
                            .variant(ButtonVariant::Danger)
                            .on_press(move |s: &mut State| {
                                if let Some(b) = &mut s.batch_rename
                                    && idx < b.rules.presets.len()
                                {
                                    b.rules.presets.remove(idx);
                                    rules_rename::save_presets(&b.rules.presets);
                                }
                            })
                            .build(k)
                            .cursor(Cursor::Pointer),
                    ),
            );
        }
    }

    let save_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            TextInput::new(&rs.preset_name)
                .width(None)
                .label(t("Nome da predefinição", "Preset name"))
                .placeholder(t("Nome para salvar as regras atuais…", "Name to save current rules…"))
                .on_edit(|s: &mut State| match &mut s.batch_rename {
                    Some(b) => &mut b.rules.preset_name,
                    None => &mut s.name_edit,
                })
                .build(k)
                .grow(1.0)
                .w(0.0),
        )
        .child(
            Button::new(t("Salvar atual", "Save current"))
                .variant(ButtonVariant::Submit)
                .disabled(rs.rules.is_empty() || rs.preset_name.text.trim().is_empty())
                .on_press(|s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        let name = b.rules.preset_name.text.trim().to_string();
                        if !name.is_empty() && !b.rules.rules.is_empty() {
                            b.rules.presets.push(RulePreset { name, rules: b.rules.rules.clone() });
                            rules_rename::save_presets(&b.rules.presets);
                            b.rules.preset_name = TextEdit::new("");
                        }
                    }
                })
                .build(k)
                .cursor(Cursor::Pointer),
        );

    let body = col()
        .w_full()
        .px(16.0)
        .pb(16.0)
        .gap(10.0)
        .child(col().w_full().max_h(260.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(list).scroll_bar_styled(ui::bar_style(k)))
        .child(save_row)
        .child(row().w_full().justify_end().child(Button::new(t("Fechar", "Close")).variant(ButtonVariant::Neutral).on_press(close_popup).build(k).cursor(Cursor::Pointer)));

    Modal::new("rules-presets-modal", t("Predefinições de Regras", "Rule Presets"))
        .open(true)
        .child(body)
        .width(500.0)
        .fit()
        .on_close(close_popup)
        .build(k, layer);
}

// ---------------------------------------------------------------------------------------------
// Modal: Analisar (step-by-step trace shared across Simple, Media, and Rules)

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_steps_analyze_modal(
    k: &rune_kit::Kit,
    modal_key: &'static str,
    title: &'static str,
    edit: &TextEdit,
    on_edit: fn(&mut State) -> &mut TextEdit,
    steps: Vec<(String, String, Option<String>)>,
    on_close: fn(&mut State),
    panel_border: Color,
    layer: &mut Vec<El>,
) {
    let sample_in = field_box(
        k,
        t("Texto de entrada", "Sample input"),
        t("Digite um nome de arquivo para testar…", "Type a filename to test…"),
        None,
        false,
        edit,
        on_edit,
        None,
    );

    let mut steps_col = col().w_full().pr(12.0).gap(4.0);
    for (idx, (label, out, err)) in steps.into_iter().enumerate() {
        let has_err = err.is_some();
        steps_col = steps_col.child(
            row()
                .key(format!("an-step-{idx}"))
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(4.0)
                .fill(k.c.bg_base)
                .border(1.0, panel_border)
                .child(text(format!("{}. {label}", idx + 1)).font(k.ty.text_xsmall_medium).color(k.c.text_muted).w(150.0).truncate())
                .child(
                    text(err.unwrap_or(out))
                        .font(k.ty.text_xsmall)
                        .color(if has_err { k.c.danger.fg } else { k.c.text_base })
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    let body = col()
        .w_full()
        .px(16.0)
        .pb(16.0)
        .gap(10.0)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(text(t("Texto de entrada:", "Sample input:")).font(k.ty.caption()).color(k.c.text_muted))
                .child(sample_in),
        )
        .child(col().w_full().max_h(260.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(steps_col).scroll_bar_styled(ui::bar_style(k)))
        .child(row().w_full().justify_end().child(Button::new(t("Fechar", "Close")).variant(ButtonVariant::Neutral).on_press(on_close).build(k).cursor(Cursor::Pointer)));

    Modal::new(modal_key, title)
        .open(true)
        .child(body)
        .width(580.0)
        .fit()
        .on_close(on_close)
        .build(k, layer);
}

fn render_analyze_modal(k: &rune_kit::Kit, br: &BatchRename, panel_border: Color, layer: &mut Vec<El>) {
    let rs = &br.rules;
    let steps = if let Some(first) = br.items.first() {
        rules_rename::analyze_sample(&rs.rules, &rs.analyze_input.text, first, &br.loc)
    } else {
        Vec::new()
    };
    render_steps_analyze_modal(
        k,
        "rules-analyze-modal",
        t("Analisar Regras", "Analyze Rules"),
        &rs.analyze_input,
        |s| match &mut s.batch_rename {
            Some(b) => &mut b.rules.analyze_input,
            None => &mut s.name_edit,
        },
        steps,
        close_popup,
        panel_border,
        layer,
    );
}

fn render_stack_context_menu(k: &rune_kit::Kit, br: &BatchRename, layer: &mut Vec<El>) -> El {
    let anchor = el().key("rules-stack-menu-anchor").size(0.0, 0.0);
    let Some((clicked_idx, at)) = br.rules.stack_menu else { return anchor };
    let rs = &br.rules;
    let target = clicked_idx.or(rs.selected).filter(|&i| i < rs.rules.len());
    let has_rules = !rs.rules.is_empty();
    let can_up = target.is_some_and(|i| i > 0);
    let can_dn = target.is_some_and(|i| i + 1 < rs.rules.len());

    let act = |label: &str, ic: Option<&'static rune::Icon>, sc: &'static str, enabled: bool, f: Box<dyn Fn(&mut State)>| {
        let mut it = MenuItem::new(label).shortcut(sc).disabled(!enabled).on_select_tx(move |s: &mut State, _: &mut Tx| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.stack_menu = None;
            }
            f(s);
        });
        if let Some(i) = ic {
            it = it.icon(i);
        }
        it
    };

    context_menu("rules-stack-menu", anchor, Some(at))
        .min_width(245.0)
        .item(act(t("Adicionar Regra", "Add Rule"), Some(&icons::PLUS), "Ins", true, Box::new(|s| {
            s.open_rule_editor(None);
        })))
        .item(act(t("Adicionar regra (acima)", "Add rule (above)"), Some(&icons::PLUS), "", target.is_some(), Box::new(move |s| {
            if let Some(i) = target {
                s.open_rule_editor_at(None, Some(i));
            }
        })))
        .item(act(t("Adicionar regra (abaixo)", "Add rule (below)"), Some(&icons::PLUS), "", target.is_some(), Box::new(move |s| {
            if let Some(i) = target {
                s.open_rule_editor_at(None, Some(i + 1));
            }
        })))
        .item(act(t("Editar Regra", "Edit Rule"), Some(&icons::M_RENAME), "Enter", target.is_some(), Box::new(move |s| {
            if let Some(i) = target {
                s.open_rule_editor(Some(i));
            }
        })))
        .item(act(t("Duplicar Regra", "Duplicate Rule"), Some(&icons::M_COPY), "Shift+Ins", target.is_some(), Box::new(move |s| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.selected = target;
                b.rules.duplicate_selected();
            }
        })))
        .item(act(t("Remover Regra", "Remove Rule"), Some(&icons::M_DELETE), "Del", target.is_some(), Box::new(move |s| {
            if let Some(b) = &mut s.batch_rename {
                if !b.rules.all_selected {
                    b.rules.selected = target;
                }
                b.rules.remove_selected();
            }
        })))
        .item(act(t("Remover Todas as Regras", "Remove All Rules"), Some(&icons::M_EMPTY_TRASH), "Shift+Del", has_rules, Box::new(|s| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.clear_all();
            }
        })))
        .separator()
        .item(act(t("Mover Para Cima", "Move Up"), Some(&icons::UP), "Ctrl+Acima", can_up, Box::new(move |s| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.selected = target;
                b.rules.move_selected(-1);
            }
        })))
        .item(act(t("Mover Para Baixo", "Move Down"), Some(&icons::CHEVRON_DOWN), "Ctrl+Abaixo", can_dn, Box::new(move |s| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.selected = target;
                b.rules.move_selected(1);
            }
        })))
        .separator()
        .item(act(t("Selecionar Tudo", "Select All"), None, "Ctrl+A", has_rules, Box::new(|s| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.select_all();
            }
        })))
        .item(
            MenuItem::new(t("Marcar Todos", "Mark All"))
                .checked(true)
                .shortcut("Shift+M")
                .disabled(!has_rules)
                .on_select_tx(|s: &mut State, _: &mut Tx| {
                    if let Some(b) = &mut s.batch_rename {
                        b.rules.stack_menu = None;
                        b.rules.set_all_enabled(true);
                    }
                }),
        )
        .item(
            MenuItem::new(t("Desmarcar Todos", "Unmark All"))
                .checked(false)
                .shortcut("Shift+U")
                .disabled(!has_rules)
                .on_select_tx(|s: &mut State, _: &mut Tx| {
                    if let Some(b) = &mut s.batch_rename {
                        b.rules.stack_menu = None;
                        b.rules.set_all_enabled(false);
                    }
                }),
        )
        .separator()
        .item(act(t("Exportar para Área de Transferência", "Export to Clipboard"), Some(&icons::M_COPY), "", has_rules, Box::new(|s| {
            if let Some(b) = &s.batch_rename {
                let txt = b.rules.export_rules_text();
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(txt);
                }
            }
        })))
        .item(act(t("Comentário...", "Comment..."), Some(&icons::M_PROPERTIES), "Shift+Enter", target.is_some(), Box::new(move |s| {
            if let Some(b) = &mut s.batch_rename
                && let Some(i) = target
            {
                b.rules.open_comment(i);
            }
        })))
        .on_close(|s: &mut State| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.stack_menu = None;
            }
        })
        .build(k, layer)
}

fn render_comment_modal(k: &rune_kit::Kit, br: &BatchRename, idx: usize, layer: &mut Vec<El>) {
    let rs = &br.rules;
    let body = col()
        .w_full()
        .px(16.0)
        .pb(16.0)
        .gap(12.0)
        .child(text_box(k, t("Comentário", "Comment"), t("Nota opcional sobre esta regra…", "Optional note about this rule…"), &rs.comment_edit, |s| {
            match &mut s.batch_rename {
                Some(b) => &mut b.rules.comment_edit,
                None => &mut s.name_edit,
            }
        }))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .justify_end()
                .child(Button::new(t("Cancelar", "Cancel")).variant(ButtonVariant::Neutral).on_press(close_popup).build(k).cursor(Cursor::Pointer))
                .child(
                    Button::new(t("Salvar", "Save"))
                        .variant(ButtonVariant::Submit)
                        .on_press(move |s: &mut State| {
                            if let Some(b) = &mut s.batch_rename {
                                if let Some(rule) = b.rules.rules.get_mut(idx) {
                                    rule.comment = b.rules.comment_edit.text.trim().to_string();
                                }
                                b.rules.popup = None;
                            }
                        })
                        .build(k)
                        .default_button()
                        .cursor(Cursor::Pointer),
                ),
        );

    Modal::new("rules-comment-modal", t("Comentário da Regra", "Rule Comment"))
        .open(true)
        .child(body)
        .width(420.0)
        .fit()
        .on_close(close_popup)
        .build(k, layer);
}
