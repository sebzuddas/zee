//! Values by their names. The panel of a workbench knows a value by its row,
//! which would tell an agent nothing.
//!
//! Every simulator shows its values as objects with a `row`, a `name`, and a
//! `kind`, which is `text`, `switch`, or `choice`.

use serde_json::{Map, Value};

use crate::Result;

/// Whether a name is meant, without regard to capitals and spaces around it.
pub fn name_matches(name: &str, wanted: &str) -> bool {
    name.trim().to_lowercase() == wanted.trim().to_lowercase()
}

fn name(row: &Value) -> &str {
    row["name"].as_str().unwrap_or_default()
}

fn choices(row: &Value) -> Vec<&str> {
    let choices = row["choices"].as_array().into_iter().flatten();
    choices.filter_map(Value::as_str).collect()
}

/// The values as an object, and what can be chosen for each choice.
pub fn described(rows: &[Value]) -> (Value, Value) {
    let mut values = Map::new();
    let mut all_choices = Map::new();
    for row in rows {
        let value = match row["kind"].as_str() {
            Some("switch") => row["is_on"].clone(),
            Some("choice") => {
                all_choices.insert(name(row).into(), row["choices"].clone());
                let chosen = row["chosen"].as_u64().unwrap_or_default() as usize;
                row["choices"][chosen].clone()
            }
            _ => row["text"].clone(),
        };
        values.insert(name(row).into(), value);
    }
    (values.into(), all_choices.into())
}

/// The row with a name. Names that only begin like it do if there is one.
pub fn find_row<'a>(rows: &'a [Value], wanted: &str) -> Result<&'a Value> {
    if let Some(row) = rows.iter().find(|row| name_matches(name(row), wanted)) {
        return Ok(row);
    }
    let wanted_start = wanted.trim().to_lowercase();
    let mut similar = rows.iter().filter(|row| {
        !wanted_start.is_empty() && name(row).to_lowercase().starts_with(&wanted_start)
    });
    if let (Some(row), None) = (similar.next(), similar.next()) {
        return Ok(row);
    }
    let names: Vec<_> = rows.iter().map(name).collect();
    Err(format!(
        "There is no value “{wanted}”. There is: {}.",
        names.join(", ")
    ))
}

/// What to type into a row for a value: its text, `1` or `0` for a switch, and
/// the number of a choice.
pub fn text_for(row: &Value, wanted: &Value) -> Result<String> {
    let title = name(row);
    match (row["kind"].as_str(), wanted) {
        (Some("switch"), Value::Bool(is_on)) => Ok(u8::from(*is_on).to_string()),
        (Some("switch"), _) => Err(format!("{title} is either true or false.")),
        (Some("choice"), Value::String(wanted)) => {
            let choices = choices(row);
            let chosen = choices.iter().position(|name| name_matches(name, wanted));
            chosen.map(|chosen| chosen.to_string()).ok_or_else(|| {
                format!(
                    "{title} cannot be “{wanted}”. Choose from: {}.",
                    choices.join(", ")
                )
            })
        }
        (Some("choice"), _) => Err(format!("{title} is one of: {}.", choices(row).join(", "))),
        (_, Value::String(text)) => Ok(text.clone()),
        (_, Value::Number(number)) => Ok(number.to_string()),
        _ => Err(format!("{title} is a number or a text.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_finds_and_types_values_by_name() {
        let rows = [
            json!({ "row": 0, "name": "Resistance", "kind": "text", "text": "1k" }),
            json!({ "row": 3, "name": "Is Open", "kind": "switch", "is_on": true }),
            json!({ "row": 4, "name": "Waveform", "kind": "choice", "choices": ["DC", "AC"], "chosen": 1 }),
        ];
        let (values, choices) = described(&rows);
        assert_eq!(
            values,
            json!({ "Resistance": "1k", "Is Open": true, "Waveform": "AC" })
        );
        assert_eq!(choices, json!({ "Waveform": ["DC", "AC"] }));
        let typed = |name: &str, value: Value| {
            let row = find_row(&rows, name)?;
            text_for(row, &value).map(|text| (row["row"].as_u64().unwrap(), text))
        };
        assert_eq!(typed("resist", json!(470)), Ok((0, "470".into())));
        assert_eq!(typed("is open", json!(false)), Ok((3, "0".into())));
        assert_eq!(typed("Waveform", json!("dc")), Ok((4, "0".into())));
        assert!(
            typed("Waveform", json!("square"))
                .unwrap_err()
                .contains("DC, AC")
        );
        assert!(
            typed("Voltage", json!(1))
                .unwrap_err()
                .contains("Resistance")
        );
        assert!(typed("", json!(1)).is_err());
    }
}
