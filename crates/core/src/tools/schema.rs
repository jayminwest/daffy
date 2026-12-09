//! The JSON Schema check behind [`Registry::validate`](super::Registry::validate).
//!
//! Every schema here is a built-in tool's, fixed in the binary, so the check
//! covers the subset those schemas use: `type` (a name or a list), `enum`,
//! `minimum`, `maximum`, `properties`, `required`, `additionalProperties:
//! false` and `items`. Each error names the field and the expected type.

use serde_json::Value;

/// Checks `input` against `schema`.
///
/// # Errors
///
/// The first failure, as text for the model.
pub fn check(schema: &Value, input: &Value) -> Result<(), String> {
    check_at(schema, input, None)
}

fn check_at(schema: &Value, v: &Value, at: Option<&str>) -> Result<(), String> {
    let field = || at.map_or_else(|| "input".to_owned(), |f| format!("field {f}"));
    if let Some(types) = schema.get("type") {
        let names = type_names(types);
        if !names.iter().any(|t| is_type(v, t)) {
            return Err(format!("{}: expected {}, got {}", field(), names.join(" or "), kind(v)));
        }
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array)
        && !options.contains(v)
    {
        let list: Vec<String> = options.iter().map(Value::to_string).collect();
        return Err(format!("{}: expected one of {}, got {v}", field(), list.join(", ")));
    }
    if let Some(n) = v.as_f64() {
        if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
            && n < min
        {
            return Err(format!("{}: expected at least {min}, got {v}", field()));
        }
        if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
            && n > max
        {
            return Err(format!("{}: expected at most {max}, got {v}", field()));
        }
    }
    if let Some(obj) = v.as_object() {
        let props = schema.get("properties").and_then(Value::as_object);
        let required = schema.get("required").and_then(Value::as_array);
        for name in required.into_iter().flatten().filter_map(Value::as_str) {
            if !obj.contains_key(name) {
                let want = props
                    .and_then(|p| p.get(name))
                    .and_then(|s| s.get("type"))
                    .map_or_else(|| "a value".to_owned(), |t| type_names(t).join(" or "));
                return Err(format!("field {} is missing: expected {want}", path(at, name)));
            }
        }
        let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
        for (name, value) in obj {
            match props.and_then(|p| p.get(name)) {
                Some(sub) => check_at(sub, value, Some(&path(at, name)))?,
                None if closed => {
                    let known: Vec<&str> =
                        props.map(|p| p.keys().map(String::as_str).collect()).unwrap_or_default();
                    return Err(format!(
                        "field {} is not allowed. Fields: {}.",
                        path(at, name),
                        known.join(", ")
                    ));
                }
                None => {}
            }
        }
    }
    if let (Some(items), Some(arr)) = (schema.get("items"), v.as_array()) {
        for (i, item) in arr.iter().enumerate() {
            check_at(items, item, Some(&format!("{}[{i}]", at.unwrap_or("input"))))?;
        }
    }
    Ok(())
}

fn path(at: Option<&str>, name: &str) -> String {
    at.map_or_else(|| name.to_owned(), |p| format!("{p}.{name}"))
}

fn type_names(t: &Value) -> Vec<&str> {
    match t {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn is_type(v: &Value, t: &str) -> bool {
    match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64(),
        _ => false,
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::check;

    fn schema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 9},
                "mode": {"enum": ["a", "b"]},
                "tags": {"type": "array", "items": {"type": "string"}},
                "opt": {"type": ["string", "integer"]},
                "sub": {"type": "object", "properties": {"x": {"type": "boolean"}}, "required": ["x"]}
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    #[test]
    fn accepts_valid_input() {
        let input = json!({"path": "a", "limit": 3, "mode": "a", "tags": ["x"], "opt": 1, "sub": {"x": true}});
        assert_eq!(check(&schema(), &input), Ok(()));
    }

    #[test]
    fn each_error_names_the_field_and_the_expected_type() {
        let cases = [
            (json!([]), "input: expected object, got array"),
            (json!({}), "field path is missing: expected string"),
            (json!({"path": 1}), "field path: expected string, got integer"),
            (json!({"path": "a", "limit": 1.5}), "field limit: expected integer, got number"),
            (json!({"path": "a", "limit": 0}), "field limit: expected at least 1"),
            (json!({"path": "a", "limit": 10}), "field limit: expected at most 9"),
            (json!({"path": "a", "mode": "c"}), "field mode: expected one of \"a\", \"b\""),
            (json!({"path": "a", "tags": [1]}), "field tags[0]: expected string, got integer"),
            (json!({"path": "a", "opt": null}), "field opt: expected string or integer, got null"),
            (json!({"path": "a", "sub": {}}), "field sub.x is missing: expected boolean"),
            (json!({"path": "a", "sub": {"x": "y"}}), "field sub.x: expected boolean, got string"),
            (json!({"path": "a", "nope": true}), "field nope is not allowed. Fields: limit, mode"),
            (json!({"path": "a", "opt": false}), "got boolean"),
        ];
        for (input, want) in cases {
            let err = check(&schema(), &input).unwrap_err();
            assert!(err.starts_with(want) || err.contains(want), "{input}: {err}");
        }
    }

    #[test]
    fn open_objects_allow_unknown_fields() {
        let open = json!({"type": "object", "properties": {}, "required": ["k"]});
        assert_eq!(check(&open, &json!({"k": 1, "other": 2})), Ok(()));
        assert_eq!(check(&open, &json!({})), Err("field k is missing: expected a value".into()));
        assert_eq!(check(&json!({"type": "null"}), &json!(null)), Ok(()));
        assert!(check(&json!({"type": "bogus"}), &json!(1)).is_err());
    }
}
