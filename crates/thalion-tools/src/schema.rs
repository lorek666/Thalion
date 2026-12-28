use serde_json::{Map, Value};

const ALLOWED_KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "description",
    "default",
];

pub(crate) fn validate_schema_definition(schema: &Value) -> Result<(), String> {
    validate_schema_node(schema, "schema")?;
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err("schema.type must be object".to_owned());
    }
    Ok(())
}

pub(crate) fn validate_arguments(schema: &Value, arguments: &Value) -> Result<(), String> {
    validate_value(schema, arguments, "args")
}

fn validate_schema_node(schema: &Value, path: &str) -> Result<(), String> {
    let object = schema
        .as_object()
        .ok_or_else(|| format!("{path} must be a schema object"))?;
    reject_unknown_keywords(object, path)?;

    let schema_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{path}.type must be a string"))?;
    if !matches!(
        schema_type,
        "object" | "string" | "integer" | "number" | "boolean" | "array"
    ) {
        return Err(format!("{path}.type is unsupported"));
    }

    if let Some(properties) = object.get("properties") {
        let properties = properties
            .as_object()
            .ok_or_else(|| format!("{path}.properties must be an object"))?;
        for (name, property_schema) in properties {
            validate_schema_node(property_schema, &format!("{path}.properties.{name}"))?;
        }
    }

    if schema_type == "object" {
        if object.get("additionalProperties") != Some(&Value::Bool(false)) {
            return Err(format!("{path}.additionalProperties must be false"));
        }
        if !object.get("properties").is_some_and(Value::is_object) {
            return Err(format!("{path}.properties must be an object"));
        }
        if let Some(required) = object.get("required") {
            let required = required
                .as_array()
                .ok_or_else(|| format!("{path}.required must be an array"))?;
            if required.iter().any(|name| !name.is_string()) {
                return Err(format!("{path}.required items must be strings"));
            }
            for name in required.iter().filter_map(Value::as_str) {
                if !object
                    .get("properties")
                    .and_then(Value::as_object)
                    .is_some_and(|properties| properties.contains_key(name))
                {
                    return Err(format!("{path}.required refers to unknown field {name}"));
                }
            }
        }
    } else if ["properties", "required", "additionalProperties"]
        .iter()
        .any(|field| object.contains_key(*field))
    {
        return Err(format!("{path} object keywords require type object"));
    }

    if schema_type == "array" {
        let items = object
            .get("items")
            .ok_or_else(|| format!("{path}.items is required for arrays"))?;
        validate_schema_node(items, &format!("{path}.items"))?;
    } else if ["items", "minItems", "maxItems"]
        .iter()
        .any(|field| object.contains_key(*field))
    {
        return Err(format!("{path} array keywords require type array"));
    }

    if schema_type != "string"
        && ["minLength", "maxLength"]
            .iter()
            .any(|field| object.contains_key(*field))
    {
        return Err(format!("{path} length keywords require type string"));
    }
    if !matches!(schema_type, "integer" | "number")
        && ["minimum", "maximum"]
            .iter()
            .any(|field| object.contains_key(*field))
    {
        return Err(format!("{path} numeric keywords require a numeric type"));
    }

    for field in ["minimum", "maximum"] {
        if object.get(field).is_some_and(|value| !value.is_number()) {
            return Err(format!("{path}.{field} must be a number"));
        }
    }
    for field in ["minLength", "maxLength", "minItems", "maxItems"] {
        if object
            .get(field)
            .is_some_and(|value| value.as_u64().is_none())
        {
            return Err(format!("{path}.{field} must be a non-negative integer"));
        }
    }
    if object
        .get("enum")
        .is_some_and(|value| !value.as_array().is_some_and(|items| !items.is_empty()))
    {
        return Err(format!("{path}.enum must be a non-empty array"));
    }
    if object
        .get("description")
        .is_some_and(|value| !value.is_string())
    {
        return Err(format!("{path}.description must be a string"));
    }

    Ok(())
}

fn reject_unknown_keywords(object: &Map<String, Value>, path: &str) -> Result<(), String> {
    if let Some(keyword) = object
        .keys()
        .find(|keyword| !ALLOWED_KEYWORDS.contains(&keyword.as_str()))
    {
        return Err(format!("{path}.{keyword} is not an allowed schema keyword"));
    }
    Ok(())
}

fn validate_value(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let object = schema
        .as_object()
        .ok_or_else(|| format!("{path} has an invalid registered schema"))?;
    let schema_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{path} has an invalid registered schema"))?;
    if !matches_type(schema_type, value) {
        return Err(format!("{path} must be {schema_type}"));
    }

    if let Some(choices) = object.get("enum").and_then(Value::as_array)
        && !choices.contains(value)
    {
        return Err(format!("{path} must match one of the allowed values"));
    }

    match schema_type {
        "object" => validate_object_value(object, value, path)?,
        "array" => validate_array_value(object, value, path)?,
        "string" => validate_string_value(object, value, path)?,
        "integer" | "number" => validate_number_value(object, value, path)?,
        "boolean" => {}
        _ => return Err(format!("{path} has an invalid registered schema")),
    }

    Ok(())
}

fn validate_object_value(
    schema: &Map<String, Value>,
    value: &Value,
    path: &str,
) -> Result<(), String> {
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{path} has an invalid registered schema"))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("{path} must be object"))?;
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for required_name in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(required_name) {
                return Err(format!("{path}.{required_name} is required"));
            }
        }
    }
    for (name, item) in object {
        let Some(property_schema) = properties.get(name) else {
            return Err(format!("{path}.{name} is not an allowed field"));
        };
        validate_value(property_schema, item, &format!("{path}.{name}"))?;
    }
    Ok(())
}

fn validate_array_value(
    schema: &Map<String, Value>,
    value: &Value,
    path: &str,
) -> Result<(), String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{path} must be array"))?;
    validate_count(schema, items.len(), "minItems", "maxItems", path)?;
    let item_schema = schema
        .get("items")
        .ok_or_else(|| format!("{path} has an invalid registered schema"))?;
    for (index, item) in items.iter().enumerate() {
        validate_value(item_schema, item, &format!("{path}[{index}]"))?;
    }
    Ok(())
}

fn validate_string_value(
    schema: &Map<String, Value>,
    value: &Value,
    path: &str,
) -> Result<(), String> {
    let string = value
        .as_str()
        .ok_or_else(|| format!("{path} must be string"))?;
    validate_count(
        schema,
        string.chars().count(),
        "minLength",
        "maxLength",
        path,
    )
}

fn validate_count(
    schema: &Map<String, Value>,
    count: usize,
    minimum_field: &str,
    maximum_field: &str,
    path: &str,
) -> Result<(), String> {
    if schema
        .get(minimum_field)
        .and_then(Value::as_u64)
        .is_some_and(|minimum| count < minimum as usize)
    {
        return Err(format!("{path} is shorter than {minimum_field}"));
    }
    if schema
        .get(maximum_field)
        .and_then(Value::as_u64)
        .is_some_and(|maximum| count > maximum as usize)
    {
        return Err(format!("{path} is longer than {maximum_field}"));
    }
    Ok(())
}

fn validate_number_value(
    schema: &Map<String, Value>,
    value: &Value,
    path: &str,
) -> Result<(), String> {
    value
        .as_f64()
        .ok_or_else(|| format!("{path} must be a number"))?;
    let exact_integer = schema.get("type").and_then(Value::as_str) == Some("integer");
    if schema.get("minimum").is_some_and(|minimum| {
        compare_number_values(value, minimum, exact_integer)
            .is_some_and(|ordering| ordering.is_lt())
    }) {
        return Err(format!("{path} is below minimum"));
    }
    if schema.get("maximum").is_some_and(|maximum| {
        compare_number_values(value, maximum, exact_integer)
            .is_some_and(|ordering| ordering.is_gt())
    }) {
        return Err(format!("{path} is above maximum"));
    }
    Ok(())
}

fn compare_number_values(
    value: &Value,
    bound: &Value,
    exact_integer: bool,
) -> Option<std::cmp::Ordering> {
    if exact_integer {
        let value = value.as_number()?;
        let bound = bound.as_number()?;
        if let Some(ordering) = compare_integer_values(value, bound) {
            return Some(ordering);
        }
    }
    value.as_f64()?.partial_cmp(&bound.as_f64()?)
}

fn compare_integer_values(
    value: &serde_json::Number,
    bound: &serde_json::Number,
) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;

    match (
        value.as_i64(),
        value.as_u64(),
        bound.as_i64(),
        bound.as_u64(),
    ) {
        (Some(value), _, Some(bound), _) => Some(value.cmp(&bound)),
        (Some(value), _, _, Some(bound)) => Some(if value < 0 {
            Ordering::Less
        } else {
            (value as u64).cmp(&bound)
        }),
        (_, Some(value), Some(bound), _) => Some(if bound < 0 {
            Ordering::Greater
        } else {
            value.cmp(&(bound as u64))
        }),
        (_, Some(value), _, Some(bound)) => Some(value.cmp(&bound)),
        _ => {
            let bound = bound.as_f64()?;
            if let Some(value) = value.as_i64() {
                compare_i64_to_f64(value, bound)
            } else {
                compare_u64_to_f64(value.as_u64()?, bound)
            }
        }
    }
}

fn compare_i64_to_f64(value: i64, bound: f64) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;

    if bound.is_nan() {
        return None;
    }
    if bound < i64::MIN as f64 {
        return Some(Ordering::Greater);
    }
    if bound >= i64::MAX as f64 {
        return Some(Ordering::Less);
    }

    let whole = bound.trunc() as i64;
    Some(match value.cmp(&whole) {
        Ordering::Equal if bound.fract() > 0.0 => Ordering::Less,
        Ordering::Equal if bound.fract() < 0.0 => Ordering::Greater,
        ordering => ordering,
    })
}

fn compare_u64_to_f64(value: u64, bound: f64) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;

    if bound.is_nan() {
        return None;
    }
    if bound < 0.0 {
        return Some(Ordering::Greater);
    }
    if bound >= u64::MAX as f64 {
        return Some(Ordering::Less);
    }

    let whole = bound.trunc() as u64;
    Some(match value.cmp(&whole) {
        Ordering::Equal if bound.fract() > 0.0 => Ordering::Less,
        Ordering::Equal if bound.fract() < 0.0 => Ordering::Greater,
        ordering => ordering,
    })
}

fn matches_type(schema_type: &str, value: &Value) -> bool {
    match schema_type {
        "object" => value.is_object(),
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{validate_arguments, validate_schema_definition};

    #[test]
    fn nested_array_objects_enforce_schema_and_argument_boundaries() {
        let schema = json!({
            "type": "object", "additionalProperties": false, "required": ["items"],
            "properties": {"items": {"type": "array", "items": {
                "type": "object", "additionalProperties": false, "required": ["name"],
                "properties": {"name": {"type": "string", "minLength": 1}}
            }}}
        });
        validate_schema_definition(&schema).unwrap();
        let valid = json!({"items": [{"name": "first"}, {"name": "second"}]});
        validate_arguments(&schema, &valid).unwrap();
        for bad in [
            json!({}),
            json!({"name": "second", "extra": false}),
            json!({"name": ""}),
            json!({"name": 3}),
        ] {
            let mut args = valid.clone();
            args["items"][1] = bad;
            assert!(validate_arguments(&schema, &args).is_err(), "{args}");
        }
        for (key, value) in [
            ("additionalProperties", json!(true)),
            ("required", json!(["missing"])),
            ("unknownKeyword", json!(false)),
        ] {
            let mut invalid = schema.clone();
            invalid["properties"]["items"]["items"][key] = value;
            assert!(validate_schema_definition(&invalid).is_err(), "{key}");
        }
    }

    #[test]
    fn integer_maximum_does_not_round_adjacent_u64_values_together() {
        let schema = json!({
            "type": "object",
            "properties": {
                "sequence": {
                    "type": "integer",
                    "maximum": 9_007_199_254_740_992_u64
                }
            },
            "required": ["sequence"],
            "additionalProperties": false
        });
        validate_schema_definition(&schema).expect("schema should be valid");

        assert!(
            validate_arguments(&schema, &json!({"sequence": 9_007_199_254_740_992_u64})).is_ok()
        );
        assert!(
            validate_arguments(&schema, &json!({"sequence": 9_007_199_254_740_993_u64})).is_err()
        );
    }

    #[test]
    fn integer_maximum_does_not_round_u64_values_against_a_float_bound() {
        let schema = json!({
            "type": "object",
            "properties": {
                "sequence": {
                    "type": "integer",
                    "maximum": 9_007_199_254_740_992_f64
                }
            },
            "required": ["sequence"],
            "additionalProperties": false
        });
        validate_schema_definition(&schema).expect("schema should be valid");

        assert!(
            validate_arguments(&schema, &json!({"sequence": 9_007_199_254_740_992_u64})).is_ok()
        );
        assert!(
            validate_arguments(&schema, &json!({"sequence": 9_007_199_254_740_993_u64})).is_err()
        );
    }

    #[test]
    fn integer_minimum_does_not_round_adjacent_i64_values_together() {
        let schema = json!({
            "type": "object",
            "properties": {
                "sequence": {
                    "type": "integer",
                    "minimum": -9_007_199_254_740_992_i64
                }
            },
            "required": ["sequence"],
            "additionalProperties": false
        });
        validate_schema_definition(&schema).expect("schema should be valid");

        assert!(
            validate_arguments(&schema, &json!({"sequence": -9_007_199_254_740_992_i64})).is_ok()
        );
        assert!(
            validate_arguments(&schema, &json!({"sequence": -9_007_199_254_740_993_i64})).is_err()
        );
    }
}
