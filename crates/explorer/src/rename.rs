//! Renaming several files at once, with a look at the result before.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::*;

use crate::change::{check_name, rename_order};

/// Where the ending of a name starts. It usually stays.
pub fn ending(name: &str, is_dir: bool) -> usize {
    let dot = name.rfind('.').filter(|&at| at > 0 && !is_dir);
    dot.unwrap_or(name.len())
}

/// `*` in the pattern stands for the old name, `#` for the number, filled up
/// with zeros to as many digits as there are `#`.
fn new_name(old: &str, is_dir: bool, number: usize, rule: &Rule) -> String {
    let (name, ending) = old.split_at(ending(old, is_dir));
    let name = if rule.find.is_empty() {
        name.to_owned()
    } else {
        name.replace(&rule.find, &rule.replace)
    };
    let pattern = if rule.pattern.is_empty() {
        "*"
    } else {
        &rule.pattern
    };
    let mut new = String::new();
    let mut rest = pattern;
    while let Some(first) = rest.chars().next() {
        let digits = rest.len() - rest.trim_start_matches('#').len();
        if digits > 0 {
            new += &format!("{number:0digits$}");
            rest = &rest[digits..];
            continue;
        }
        if first == '*' {
            new += &name;
        } else {
            new.push(first);
        }
        rest = &rest[first.len_utf8()..];
    }
    new + ending
}

#[derive(Default)]
struct Rule {
    pattern: String,
    find: String,
    replace: String,
}

pub struct Item {
    pub name: String,
    pub is_dir: bool,
}

/// New names, and what is wrong with them.
fn preview(
    items: &[Item],
    others: &HashSet<String>,
    rule: &Rule,
) -> Vec<(SharedString, Option<&'static str>)> {
    let new: Vec<String> = items
        .iter()
        .zip(1..)
        .map(|(item, number)| new_name(&item.name, item.is_dir, number, rule))
        .collect();
    let lower: Vec<String> = new.iter().map(|name| name.to_lowercase()).collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for name in &lower {
        *uses.entry(name).or_default() += 1;
    }
    let old = items.iter().map(|item| item.name.to_lowercase());
    let circle = rename_order(&old.zip(lower.iter().cloned()).collect::<Vec<_>>()).is_none();
    new.iter()
        .zip(&lower)
        .map(|(name, lower)| {
            let problem = match check_name(name) {
                Err(reason) => Some(reason),
                Ok(()) if uses[lower.as_str()] > 1 => {
                    Some(tr!("Used more than once", "Kommt mehrfach vor"))
                }
                Ok(()) if others.contains(lower) => {
                    Some(tr!("Already exists here", "Gibt es hier schon"))
                }
                Ok(()) => circle.then_some(tr!(
                    "Names cannot be swapped in a circle",
                    "Namen lassen sich nicht im Kreis tauschen"
                )),
            };
            (name.clone().into(), problem)
        })
        .collect()
}

pub enum RenameEvent {
    /// Old and new names.
    Rename(Vec<(String, String)>),
    Cancel,
}

pub struct RenameMany {
    items: Vec<Item>,
    /// Lower-case names of the other files in the folder.
    others: HashSet<String>,
    inputs: [Entity<InputState>; 3],
    new: Vec<(SharedString, Option<&'static str>)>,
    _events: Vec<Subscription>,
}

impl EventEmitter<RenameEvent> for RenameMany {}

impl RenameMany {
    pub fn new(
        items: Vec<Item>,
        others: HashSet<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let inputs = [
            ("*", ""),
            ("", tr!("text in the old name", "Text im alten Namen")),
            ("", tr!("empty removes the text", "leer entfernt den Text")),
        ];
        let inputs = inputs.map(|(value, hint)| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(hint)
            })
        });
        let events = inputs.iter().map(|input| {
            cx.subscribe(input, |this, _, event, cx| match event {
                InputEvent::Change => this.update(cx),
                InputEvent::PressEnter { .. } => this.apply(cx),
                _ => {}
            })
        });
        let events = events.collect();
        inputs[0].update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let mut this = Self {
            items,
            others,
            inputs,
            new: Vec::new(),
            _events: events,
        };
        this.update(cx);
        this
    }

    fn update(&mut self, cx: &mut Context<Self>) {
        let [pattern, find, replace] = self
            .inputs
            .each_ref()
            .map(|input| input.read(cx).value().to_string());
        let rule = Rule {
            pattern,
            find,
            replace,
        };
        self.new = preview(&self.items, &self.others, &rule);
        cx.notify();
    }

    /// Pairs that differ, or `None` while something is wrong.
    fn changes(&self) -> Option<Vec<(String, String)>> {
        if self.new.iter().any(|(_, problem)| problem.is_some()) {
            return None;
        }
        let pairs = self.items.iter().zip(&self.new);
        let pairs = pairs.filter(|(item, (new, _))| item.name != **new);
        let pairs: Vec<_> = pairs
            .map(|(item, (new, _))| (item.name.clone(), new.to_string()))
            .collect();
        (!pairs.is_empty()).then_some(pairs)
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if let Some(changes) = self.changes() {
            cx.emit(RenameEvent::Rename(changes));
        }
    }

    fn render_rows(&self, rows: Range<usize>, cx: &App) -> Vec<Div> {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let column = || div().flex_1().min_w_0().truncate();
        rows.map(|row| {
            let (new, problem) = &self.new[row];
            let same = self.items[row].name == **new;
            let new = match problem {
                None => column().child(new.clone()),
                Some(problem) => column()
                    .text_color(danger)
                    .child(format!("{new}  ({problem})")),
            };
            h_flex()
                .w_full()
                .h(px(26.))
                .gap_3()
                .px_3()
                .child(
                    column()
                        .text_color(muted)
                        .child(self.items[row].name.clone()),
                )
                .child(div().flex_shrink_0().text_color(muted).child("→"))
                .child(if same { new.text_color(muted) } else { new })
        })
        .collect()
    }
}

impl Render for RenameMany {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let changes = self.changes().map_or(0, |changes| changes.len());
        let problems = self.new.iter().filter(|(_, problem)| problem.is_some());
        let summary = match problems.count() {
            0 if changes == 0 => tr!("No changes yet", "Noch keine Änderung").into(),
            0 => trf!(
                "{changes} of {} will be renamed",
                "{changes} von {} werden umbenannt",
                self.items.len()
            ),
            count => trf!(
                "Names that do not work: {count}",
                "{count} Namen gehen so nicht"
            ),
        };
        let labels = [
            tr!("New name", "Neuer Name"),
            tr!("Find", "Suchen"),
            tr!("Replace with", "Ersetzen durch"),
        ];
        let fields = self.inputs.iter().zip(labels).map(|(input, label)| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().text_xs().text_color(muted).child(label))
                .child(Input::new(input).small())
        });
        v_flex()
            .key_context("RenameMany")
            .absolute()
            .inset_0()
            .occlude()
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .p_3()
                    .border_b_1()
                    .border_color(border)
                    .child(div().font_weight(FontWeight::MEDIUM).child(trf!(
                        "Rename {} items",
                        "{} Elemente umbenennen",
                        self.items.len()
                    )))
                    .child(h_flex().gap_3().children(fields))
                    .child(div().text_xs().text_color(muted).child(tr!(
                        "* is the old name, # the number, ### gives 001. The extension stays.",
                        "* ist der bisherige Name, # die Nummer, ### ergibt 001. Die Endung bleibt."
                    ))),
            )
            .child(
                div().flex_1().min_h_0().child(
                    uniform_list(
                        "new-names",
                        self.items.len(),
                        cx.processor(|this, rows, _, cx| this.render_rows(rows, cx)),
                    )
                    .size_full()
                    .py_1(),
                ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(border)
                    .child(div().flex_1().text_color(muted).child(summary))
                    .child(
                        Button::new("cancel")
                            .label(tr!("Cancel", "Abbrechen"))
                            .small()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(RenameEvent::Cancel))),
                    )
                    .child(
                        Button::new("rename")
                            .label(tr!("Rename", "Umbenennen"))
                            .primary()
                            .small()
                            .disabled(changes == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Item, Rule, new_name, preview};

    fn rule(pattern: &str, find: &str, replace: &str) -> Rule {
        Rule {
            pattern: pattern.into(),
            find: find.into(),
            replace: replace.into(),
        }
    }

    #[core::prelude::v1::test]
    fn builds_names() {
        let name = |old: &str, pattern: &str, find: &str, replace: &str| {
            new_name(old, false, 7, &rule(pattern, find, replace))
        };
        assert_eq!(name("IMG_1.JPG", "Urlaub ###", "", ""), "Urlaub 007.JPG");
        assert_eq!(name("IMG_1.JPG", "#-*", "IMG_", ""), "7-1.JPG");
        assert_eq!(
            name("größe.ä.txt", "* ü *", "ö", "oe"),
            "groeße.ä ü groeße.ä.txt"
        );
        assert_eq!(name(".git", "", "", ""), ".git");
        assert_eq!(
            name("txt.txt", "*", "txt", "a"),
            "a.txt",
            "never the ending"
        );
        assert_eq!(new_name("v1.2", true, 1, &rule("*!", "", "")), "v1.2!");
    }

    #[core::prelude::v1::test]
    fn finds_problems() {
        let items = ["1.txt", "2.txt", "a.txt"].map(|name| Item {
            name: name.into(),
            is_dir: false,
        });
        let others = ["b.txt".to_owned()].into();
        let problems = |pattern: &str, find: &str, replace: &str| {
            let new = preview(&items, &others, &rule(pattern, find, replace));
            new.iter()
                .map(|(_, problem)| problem.is_some())
                .collect::<Vec<_>>()
        };
        assert_eq!(problems("*", "", ""), [false; 3]);
        assert_eq!(problems("same", "", ""), [true; 3]);
        assert_eq!(problems("*", "a", "B"), [false, false, true], "exists");
        assert_eq!(problems("*", "1", "2"), [true, true, false], "twice");
        assert_eq!(problems("*?", "", ""), [true; 3]);
        assert_eq!(problems("#", "", ""), [false; 3]);
    }
}
