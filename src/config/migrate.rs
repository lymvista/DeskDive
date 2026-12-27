use super::{
    AppConfig,
    credentials::{io_error, lock, replace, sibling, write_new},
    invalid, looks_secret,
};
use crate::models::ModelError;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use toml_edit::{DocumentMut, Item, TableLike, value};

pub struct MigrationPreview {
    pub toml: String,
    pub diff: String,
}

fn rename(table: &mut dyn TableLike, old: &str, new: &str) {
    let Some(key) = table.key(old) else { return };
    let decor = key.leaf_decor().clone();
    let item = table.remove(old).unwrap();
    table.insert(new, item);
    *table.key_mut(new).unwrap().leaf_decor_mut() = decor;
}

// One full-context hunk. Retain matching lines as context across table edits.
fn unified_diff(before: &str, after: &str) -> String {
    if before == after {
        return String::new();
    }
    let old = before.split_inclusive('\n');
    let new = after.split_inclusive('\n').collect::<Vec<_>>();
    let mut diff = format!(
        "--- a/deskdive.toml\n+++ b/deskdive.toml\n@@ -1,{} +1,{} @@\n",
        before.lines().count(),
        new.len()
    );
    let mut emit = |mark: char, line: &str| {
        diff.push(mark);
        diff.push_str(line);
        if !line.ends_with('\n') {
            diff.push_str("\n\\ No newline at end of file\n");
        }
    };
    let mut rest = &new[..];
    for line in old {
        if let Some(index) = rest.iter().position(|&s| s == line) {
            for addition in &rest[..index] {
                emit('+', addition);
            }
            emit(' ', line);
            rest = &rest[index + 1..];
        } else {
            emit('-', line);
        }
    }
    for addition in rest {
        emit('+', addition);
    }
    diff
}

/// Strip only an empty retired table. A populated table needs an operator edit.
pub(super) fn remove_empty_uplinks(doc: &mut DocumentMut) -> Result<bool, ModelError> {
    let Some(old) = doc.get("uplinks") else {
        return Ok(false);
    };
    if !old.as_table_like().is_some_and(|table| table.is_empty()) {
        return Err(invalid(
            "Migrate [uplinks] to [shell] and [shells.<name>] before loading this file",
        ));
    }
    doc.remove("uplinks");
    Ok(true)
}

const MOTOR_CONTROL_FIELDS: &[&str] = &[
    "grounding_space",
    "grounding_max_tokens",
    "vision_format",
    "grounding_format",
    "grounding_refine",
];

fn remove_entry(table: &mut dyn TableLike, name: &str) -> Option<(toml_edit::Key, Item)> {
    let key = table.key(name)?.clone();
    let item = table.remove(name)?;
    Some((key, item))
}

fn insert_entry(table: &mut dyn TableLike, key: &toml_edit::Key, item: Item) {
    table.insert(key.get(), item);
    if let Some(mut inserted) = table.key_mut(key.get()) {
        *inserted.leaf_decor_mut() = key.leaf_decor().clone();
    }
}

pub(super) fn migrate_document(
    source: &str,
    mut doc: DocumentMut,
) -> Result<DocumentMut, ModelError> {
    if looks_secret(source) {
        return Err(invalid("Remove literal credentials before migration"));
    }
    // AppConfig normalizes v0.3 and retains v1 role-specific overrides.
    let expected = AppConfig::from_toml_str(source)?;
    remove_empty_uplinks(&mut doc)?;
    let motor = doc
        .get("routing")
        .and_then(Item::as_table_like)
        .and_then(|routing| routing.get("motor"))
        .and_then(Item::as_str)
        .map(str::to_owned);
    let mut control_entries = Vec::new();
    rename(doc.as_table_mut(), "profiles", "providers");
    if let Some(providers) = doc.get_mut("providers").and_then(Item::as_table_like_mut) {
        for (name, provider) in providers.iter_mut() {
            let is_motor = motor.as_deref() == Some(name.get());
            let inline = provider.is_inline_table();
            let table = provider
                .as_table_like_mut()
                .ok_or_else(|| invalid("Invalid profile"))?;
            rename(table, "adapter", "kind");
            for &field in MOTOR_CONTROL_FIELDS {
                if let Some((mut key, mut item)) = remove_entry(table, field)
                    && is_motor
                {
                    if inline {
                        key.leaf_decor_mut().clear();
                        if let Some(val) = item.as_value_mut() {
                            val.decor_mut().clear();
                        }
                    }
                    control_entries.push((key, item));
                }
            }
        }
    }
    if let Some(roi) = doc.remove_entry("verify_roi") {
        control_entries.push(roi);
    }
    if !control_entries.is_empty() {
        if let Some(control) = doc.get_mut("control").and_then(Item::as_table_like_mut) {
            for (key, item) in control_entries {
                insert_entry(control, &key, item);
            }
        } else {
            let mut control = toml_edit::Table::new();
            for (key, item) in control_entries {
                control.insert_formatted(&key, item);
            }
            doc["control"] = Item::Table(control);
        }
    }
    if !doc.contains_key("version") {
        doc["version"] = value(1);
    }
    if let Some(routing) = doc.get_mut("routing").and_then(Item::as_table_like_mut)
        && !routing.contains_key("decide")
    {
        routing.insert("decide", value("local"));
    }
    let toml = doc.to_string();
    let migrated = AppConfig::from_toml_str(&toml)?;
    if migrated != expected {
        return Err(invalid("Migration changed routing settings"));
    }
    Ok(doc)
}

pub fn preview_legacy_toml(source: &str) -> Result<MigrationPreview, ModelError> {
    let doc = source
        .parse::<DocumentMut>()
        .map_err(|_| invalid("Invalid legacy TOML"))?;
    let toml = migrate_document(source, doc)?.to_string();
    Ok(MigrationPreview {
        diff: unified_diff(source, &toml),
        toml,
    })
}

/// Recheck both sides of the preview under the write lock before backing up.
/// Returns the backup path only when the migration changed the file.
pub fn apply_migration(
    path: &Path,
    preview: &MigrationPreview,
) -> Result<Option<PathBuf>, ModelError> {
    let _guard = lock(path).map_err(io_error)?;
    let source = fs::read_to_string(path).map_err(io_error)?;
    let current = preview_legacy_toml(&source)?;
    if current.toml != preview.toml || current.diff != preview.diff {
        return Err(invalid("Configuration changed. Preview migration again"));
    }
    if current.diff.is_empty() {
        return Ok(None);
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| invalid("Invalid system time"))?
        .as_nanos();
    let backup = sibling(path, format!("{stamp}.bak"));
    write_new(&backup, source.as_bytes()).map_err(io_error)?;
    replace(path, current.toml.as_bytes()).map_err(io_error)?;
    Ok(Some(backup))
}
