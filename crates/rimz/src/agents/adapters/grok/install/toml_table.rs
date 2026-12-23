use std::path::Path;

use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, Value};

use crate::agents::{
    AgentErr, HookInstallFilePreview, Result, provider_file, read_optional_file, settings_json,
};

const AGENT: &str = "grok";

#[derive(Clone, Copy)]
pub(super) struct NestedTable {
    parent: &'static str,
    child: &'static str,
}

pub(super) enum StateChange {
    Keep,
    Write(String),
    Remove,
}

impl StateChange {
    pub(super) fn plan(
        state_path: &Path,
        displaced_record: Option<String>,
        keeps_record: bool,
    ) -> Result<Self> {
        if let Some(record) = displaced_record {
            Ok(Self::Write(record))
        } else if !keeps_record && settings_json::read_optional_bytes(AGENT, state_path)?.is_some()
        {
            Ok(Self::Remove)
        } else {
            Ok(Self::Keep)
        }
    }

    pub(super) fn apply(&self, state_path: &Path) -> Result<()> {
        match self {
            Self::Keep => Ok(()),
            Self::Write(text) => {
                provider_file::write_bytes_mode(state_path, text.as_bytes(), 0o600)?;
                Ok(())
            }
            Self::Remove => {
                provider_file::remove_file(state_path)?;
                Ok(())
            }
        }
    }

    pub(super) fn preview(&self, state_path: &Path) -> Result<Option<HookInstallFilePreview>> {
        let candidate = match self {
            Self::Keep => return Ok(None),
            Self::Write(text) => text.clone(),
            Self::Remove => String::new(),
        };
        let original = read_optional_file(AGENT, state_path)?;
        Ok(Some(HookInstallFilePreview {
            path: state_path.to_path_buf(),
            existed: original.is_some(),
            original,
            candidate,
        }))
    }
}

pub(super) enum TableStrip {
    Keep,
    Restore(TomlTableEntry),
    Remove,
}

pub(super) fn remove_state_if_present(state_path: &Path) -> Result<bool> {
    if state_path.exists() {
        provider_file::remove_file(state_path)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub(super) enum TomlTableEntry {
    Table(Table),
    Inline(InlineTable),
}

impl TomlTableEntry {
    fn from_item(item: &Item) -> Option<Self> {
        match item {
            Item::Table(table) => Some(Self::Table(table.clone())),
            Item::Value(Value::InlineTable(inline)) => Some(Self::Inline(inline.clone())),
            _ => None,
        }
    }

    pub(super) fn as_table_like(&self) -> &dyn TableLike {
        match self {
            Self::Table(table) => table,
            Self::Inline(inline) => inline,
        }
    }

    fn into_table(self) -> Table {
        match self {
            Self::Table(table) => table,
            Self::Inline(inline) => inline.into_table(),
        }
    }

    fn into_inline_table(self) -> InlineTable {
        match self {
            Self::Table(table) => table.into_inline_table(),
            Self::Inline(inline) => inline,
        }
    }
}

pub(super) fn parse_doc(path: &Path, text: &str) -> Result<DocumentMut> {
    text.parse::<DocumentMut>()
        .map_err(|source| AgentErr::InstallParse {
            agent: AGENT,
            path: path.to_path_buf(),
            source: Box::new(source),
        })
}

pub(super) fn item_type_name(item: &Item) -> &'static str {
    match item {
        Item::None => "none",
        Item::Table(_) => "table",
        Item::ArrayOfTables(_) => "array of tables",
        Item::Value(value) => match value {
            Value::String(_) => "string",
            Value::Integer(_) => "integer",
            Value::Float(_) => "float",
            Value::Boolean(_) => "boolean",
            Value::Datetime(_) => "datetime",
            Value::Array(_) => "array",
            Value::InlineTable(_) => "inline table",
        },
    }
}

impl NestedTable {
    pub(super) const fn new(parent: &'static str, child: &'static str) -> Self {
        Self { parent, child }
    }

    pub(super) fn inspect(self, path: &Path, doc: &DocumentMut) -> Result<Option<TomlTableEntry>> {
        let Some(parent) = doc.get(self.parent) else {
            return Ok(None);
        };
        let Some(parent_table) = parent.as_table_like() else {
            return Err(AgentErr::Install {
                agent: AGENT,
                reason: format!(
                    "expected `{}` in {} to be a TOML table; found {}",
                    self.parent,
                    path.display(),
                    item_type_name(parent),
                ),
            });
        };
        let Some(child) = parent_table.get(self.child) else {
            return Ok(None);
        };
        let Some(table) = TomlTableEntry::from_item(child) else {
            return Err(AgentErr::Install {
                agent: AGENT,
                reason: format!(
                    "expected `{}.{}` in {} to be a TOML table; found {}",
                    self.parent,
                    self.child,
                    path.display(),
                    item_type_name(child),
                ),
            });
        };
        Ok(Some(table))
    }

    pub(super) fn read(self, config_path: &Path) -> Result<Option<TomlTableEntry>> {
        let Some(text) = read_optional_file(AGENT, config_path)? else {
            return Ok(None);
        };
        let doc = parse_doc(config_path, &text)?;
        self.inspect(config_path, &doc)
    }

    pub(super) fn read_classified<M>(
        self,
        config_path: &Path,
        classify: impl FnOnce(&TomlTableEntry) -> Result<M>,
    ) -> Option<(TomlTableEntry, M)> {
        let table = self.read(config_path).ok()??;
        let mode = classify(&table).ok()?;
        Some((table, mode))
    }

    pub(super) fn table_like_mut(self, doc: &mut DocumentMut) -> Option<&mut dyn TableLike> {
        doc.get_mut(self.parent)
            .and_then(Item::as_table_like_mut)
            .and_then(|parent| parent.get_mut(self.child))
            .and_then(Item::as_table_like_mut)
    }

    pub(super) fn insert_fresh(
        self,
        doc: &mut DocumentMut,
        populate: impl FnOnce(&mut dyn TableLike),
    ) {
        let prefix = new_table_prefix(doc);
        if let Some(Item::Value(Value::InlineTable(parent_inline))) = doc.get_mut(self.parent) {
            let mut child = InlineTable::new();
            populate(&mut child);
            child.fmt();
            parent_inline.insert(self.child, Value::InlineTable(child));
            if let Some(mut key) = parent_inline.key_mut(self.child) {
                key.leaf_decor_mut().set_prefix(" ");
            }
            if let Some(val) = parent_inline.get_mut(self.child) {
                val.decor_mut().set_prefix(" ");
                val.decor_mut().set_suffix(" ");
            }
            return;
        }

        let mut child = Table::new();
        child.set_position(Some(isize::MAX));
        child.decor_mut().set_prefix(prefix);
        populate(&mut child);

        if let Some(Item::Table(parent)) = doc.get_mut(self.parent) {
            parent.insert(self.child, Item::Table(child));
        } else {
            let mut parent = Table::new();
            parent.set_implicit(true);
            parent.insert(self.child, Item::Table(child));
            doc.insert(self.parent, Item::Table(parent));
        }
    }

    pub(super) fn replace(
        self,
        doc: &mut DocumentMut,
        populate: impl FnOnce(&mut dyn TableLike),
    ) -> bool {
        let Some(existing) = doc
            .get_mut(self.parent)
            .and_then(Item::as_table_like_mut)
            .and_then(|parent| parent.get_mut(self.child))
        else {
            return false;
        };
        match existing {
            Item::Table(table) => {
                table.clear();
                populate(table);
                true
            }
            Item::Value(Value::InlineTable(inline)) => {
                let outer_decor = inline.decor().clone();
                let mut replacement = InlineTable::new();
                populate(&mut replacement);
                replacement.fmt();
                *replacement.decor_mut() = outer_decor;
                *inline = replacement;
                true
            }
            _ => false,
        }
    }

    pub(super) fn render_record(self, table: &TomlTableEntry) -> String {
        let mut record = DocumentMut::new();
        match table {
            TomlTableEntry::Table(table) => {
                let mut saved = table.clone();
                saved.set_position(None);
                saved.decor_mut().set_prefix("");
                saved.decor_mut().set_suffix("");
                let mut parent = Table::new();
                if saved.is_dotted() {
                    parent.set_dotted(true);
                } else {
                    parent.set_implicit(true);
                }
                parent.insert(self.child, Item::Table(saved));
                record.insert(self.parent, Item::Table(parent));
            }
            TomlTableEntry::Inline(inline) => {
                let mut saved = inline.clone();
                saved.decor_mut().set_prefix(" ");
                saved.decor_mut().set_suffix("");
                let mut parent = Table::new();
                parent.insert(self.child, Item::Value(Value::InlineTable(saved)));
                record.insert(self.parent, Item::Table(parent));
            }
        }
        record.to_string()
    }

    pub(super) fn read_record(self, state_path: &Path) -> Result<Option<TomlTableEntry>> {
        let Some(text) = read_optional_file(AGENT, state_path)? else {
            return Ok(None);
        };
        let doc = parse_doc(state_path, &text)?;
        let invalid = || AgentErr::Install {
            agent: AGENT,
            reason: format!(
                "expected {} to contain only a `[{}.{}]` table",
                state_path.display(),
                self.parent,
                self.child,
            ),
        };
        if doc.len() != 1 {
            return Err(invalid());
        }
        let Some(parent_table) = doc.get(self.parent).and_then(Item::as_table_like) else {
            return Err(invalid());
        };
        if parent_table.len() != 1 {
            return Err(invalid());
        }
        let Some(child) = parent_table
            .get(self.child)
            .and_then(TomlTableEntry::from_item)
        else {
            return Err(invalid());
        };
        Ok(Some(child))
    }

    pub(super) fn matches_canonical(
        self,
        existing: &TomlTableEntry,
        populate: impl FnOnce(&mut dyn TableLike),
    ) -> bool {
        let mut canonical = Table::new();
        populate(&mut canonical);
        let left_val = toml::from_str::<toml::Value>(&self.render_record(existing)).ok();
        let right_val =
            toml::from_str::<toml::Value>(&self.render_record(&TomlTableEntry::Table(canonical)))
                .ok();
        left_val.is_some() && left_val == right_val
    }

    pub(super) fn plan_strip(self, state_path: &Path) -> Result<TableStrip> {
        Ok(match self.read_record(state_path)? {
            Some(restored) => TableStrip::Restore(restored),
            None => TableStrip::Remove,
        })
    }

    pub(super) fn apply_strip(self, doc: &mut DocumentMut, strip: TableStrip) -> bool {
        match strip {
            TableStrip::Keep => return false,
            TableStrip::Restore(restored) => self.restore(doc, restored),
            TableStrip::Remove => self.remove(doc),
        }
        true
    }

    fn restore(self, doc: &mut DocumentMut, restored: TomlTableEntry) {
        let Some(current) = doc
            .get_mut(self.parent)
            .and_then(Item::as_table_like_mut)
            .and_then(|parent| parent.get_mut(self.child))
        else {
            return;
        };
        match current {
            Item::Table(cur) => {
                let mut table = restored.into_table();
                set_table_positions(&mut table, cur.position());
                table.set_dotted(cur.is_dotted());
                *table.decor_mut() = cur.decor().clone();
                *cur = table;
            }
            Item::Value(Value::InlineTable(cur)) => {
                let mut inline = restored.into_inline_table();
                *inline.decor_mut() = cur.decor().clone();
                *cur = inline;
            }
            _ => {}
        }
    }

    fn remove(self, doc: &mut DocumentMut) {
        let remove_parent = match doc.get_mut(self.parent) {
            Some(Item::Table(parent_table)) => {
                parent_table.remove(self.child);
                parent_table.is_empty() && parent_table.is_implicit()
            }
            Some(Item::Value(Value::InlineTable(parent_inline))) => {
                parent_inline.remove(self.child);
                false
            }
            _ => false,
        };
        if remove_parent {
            doc.remove(self.parent);
        }
    }
}

fn new_table_prefix(doc: &DocumentMut) -> &'static str {
    let rendered = doc.to_string();
    if rendered.is_empty() || rendered.ends_with("\n\n") {
        ""
    } else if rendered.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    }
}

fn set_table_positions(table: &mut Table, position: Option<isize>) {
    table.set_position(position);
    for (_, item) in table.iter_mut() {
        if let Item::Table(sub) = item {
            set_table_positions(sub, position);
        }
    }
}
