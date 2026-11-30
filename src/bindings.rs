use std::collections::BTreeMap;

use crate::{
    error::Error,
    key_parser,
    menu::{Menu, PendingMenu},
    ops::Op,
};
use crossterm::event::{KeyCode, KeyModifiers};

pub struct Bindings {
    vec: Vec<Binding>,
    /// Every operation each menu can bind, bound or not, for the list of them.
    table: Vec<Listed>,
}

/// An operation as the list of bindings shows it.
pub(crate) struct Listed {
    pub menu: Menu,
    pub op: Op,
    pub keys: Vec<String>,
    /// Whether the user set the keys.
    pub set_by_user: bool,
    pub default: Vec<String>,
}

// Used to parse the bindings coming out of `figment`. If there are any issues,
// these are collected so the user can be informed.
impl TryFrom<BTreeMap<Menu, BTreeMap<Op, Vec<String>>>> for Bindings {
    type Error = crate::error::Error;

    fn try_from(value: BTreeMap<Menu, BTreeMap<Op, Vec<String>>>) -> Result<Self, Self::Error> {
        let mut bindings = Vec::new();
        let mut table = Vec::new();
        let mut bad_bindings = Vec::new();
        for (menu, ops) in value {
            for (op, binds) in ops {
                if !matches!(op, Op::ToggleArg(_) | Op::MoveToScreenLine(_)) {
                    table.push(Listed {
                        menu,
                        op: op.clone(),
                        keys: binds.clone(),
                        set_by_user: false,
                        default: binds.clone(),
                    });
                }
                for keys in binds {
                    if let Some(binding) = Binding::parse(menu, &keys, op.clone()) {
                        bindings.push(binding);
                    } else {
                        bad_bindings.push(format!(
                            "- {}.{} = {} (not a key)",
                            menu.as_ref(),
                            op.config_name(),
                            keys
                        ));
                    }
                }
            }
        }

        // If any bindings are bad, present them all to the user as an error.
        if !bad_bindings.is_empty() {
            return Err(Error::Bindings {
                bad_key_bindings: bad_bindings,
            });
        }

        Ok(Self {
            vec: bindings,
            table,
        })
    }
}

impl Bindings {
    /// Says which bindings the user set, given whether they set each binding's
    /// path (`root.move_down`), and the default bindings. User-set bindings displace
    /// conflicting default bindings in the same menu; two user-set bindings that conflict
    /// with each other are an error.
    pub(crate) fn set_by_user(
        mut self,
        defaults: &BTreeMap<Menu, BTreeMap<Op, Vec<String>>>,
        is_set: impl Fn(&str) -> bool,
    ) -> Result<Self, Error> {
        let is_user =
            |menu: Menu, op: &Op| is_set(&format!("{}.{}", menu.as_ref(), op.config_name()));

        let user_bindings: Vec<&Binding> =
            self.vec.iter().filter(|b| is_user(b.menu, &b.op)).collect();

        let mut conflicts = Vec::new();
        for (i, a) in user_bindings.iter().enumerate() {
            for b in &user_bindings[i + 1..] {
                if a.menu == b.menu && a.op != b.op && keys_conflict(&a.keys, &b.keys) {
                    conflicts.push(format!(
                        "- {}.{} = {} conflicts with {}.{} = {}",
                        a.menu.as_ref(),
                        a.op.config_name(),
                        a.raw,
                        b.menu.as_ref(),
                        b.op.config_name(),
                        b.raw,
                    ));
                }
            }
        }
        if !conflicts.is_empty() {
            return Err(Error::Bindings {
                bad_key_bindings: conflicts,
            });
        }

        let user_keys: Vec<(Menu, Vec<(KeyModifiers, KeyCode)>)> = user_bindings
            .into_iter()
            .map(|b| (b.menu, b.keys.clone()))
            .collect();

        self.vec.retain(|b| {
            is_user(b.menu, &b.op)
                || !user_keys
                    .iter()
                    .any(|(m, k)| *m == b.menu && keys_conflict(&b.keys, k))
        });

        for listed in &mut self.table {
            listed.set_by_user = is_user(listed.menu, &listed.op);
            listed.default = defaults
                .get(&listed.menu)
                .and_then(|ops| ops.get(&listed.op))
                .cloned()
                .unwrap_or_default();
            if !listed.set_by_user {
                listed.keys.retain(|raw| {
                    key_parser::parse_config_keys(raw)
                        .ok()
                        .is_none_or(|(_, parsed)| {
                            !user_keys
                                .iter()
                                .any(|(m, k)| *m == listed.menu && keys_conflict(&parsed, k))
                        })
                });
            }
        }
        Ok(self)
    }

    /// Every operation each menu can bind, in order of menu.
    pub(crate) fn table(&self) -> &[Listed] {
        &self.table
    }

    pub(crate) fn match_bindings<'a>(
        &'a self,
        pending: &'a Menu,
        events: &'a [(KeyModifiers, KeyCode)],
    ) -> impl Iterator<Item = &'a Binding> + 'a {
        self.vec
            .iter()
            .filter(move |binding| &binding.menu == pending)
            .filter(|binding| binding.keys.starts_with(events))
    }

    /// Whether `key` does something at the top level, alone or as the first of
    /// several keys.
    pub(crate) fn binds_at_top_level(&self, key: char) -> bool {
        self.match_bindings(&Menu::Root, &[(KeyModifiers::NONE, KeyCode::Char(key))])
            .next()
            .is_some()
    }

    /// The bindings a menu lists. The help lists the top-level keys, and its
    /// own but for closing it.
    pub(crate) fn list<'a>(&'a self, pending: &Menu) -> impl Iterator<Item = &'a Binding> {
        let pending = *pending;
        self.vec
            .iter()
            .filter(|keybind| !matches!(keybind.op, Op::ToggleArg(_)))
            .filter(move |keybind| match pending {
                Menu::Help => {
                    (keybind.menu == Menu::Help && keybind.op != Op::Quit)
                        || (keybind.menu == Menu::Root && keybind.op != Op::OpenMenu(Menu::Help))
                }
                menu => keybind.menu == menu,
            })
    }

    pub(crate) fn arg_list<'a>(
        &'a self,
        pending: &'a PendingMenu,
    ) -> impl Iterator<Item = &'a Binding> {
        let expected = if pending.menu == Menu::Help {
            Menu::Root
        } else {
            pending.menu
        };

        self.vec
            .iter()
            .filter(|keybind| {
                if let Op::ToggleArg(ref arg) = keybind.op {
                    pending.args.contains_key(arg.as_str())
                } else {
                    false
                }
            })
            .filter(move |keybind| keybind.menu == expected)
    }
}

/// Whether two key sequences in the same menu conflict (are equal or one is a prefix of the
/// other, which would make `handle_key_input` wait ambiguously).
fn keys_conflict(a: &[(KeyModifiers, KeyCode)], b: &[(KeyModifiers, KeyCode)]) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub(crate) struct Binding {
    pub menu: Menu,
    pub raw: String,
    pub keys: Vec<(KeyModifiers, KeyCode)>,
    pub op: Op,
}

impl Binding {
    /// Attempt to parse the key combination passed in. If it fails, `None` is
    /// returned; the caller should report this to the user.
    pub fn parse(menu: Menu, raw_keys: &str, op: Op) -> Option<Self> {
        if let Ok(("", keys)) = key_parser::parse_config_keys(raw_keys) {
            Some(Self {
                menu,
                raw: raw_keys.to_string(),
                keys,
                op,
            })
        } else {
            None
        }
    }
}
