//! Every argument a tool declares refuses a value it cannot use, and the
//! refusal names the key and what the caller sent.
//!
//! The sweeps walk the `inputSchema` of every tool, nested objects and array
//! items included, and call the real `call_tool` entry point. No browser is
//! needed: a refused call never reaches one, which the sweeps also check.

use super::*;
use serde_json::json;

/// One step of a path to a declared property.
#[derive(Clone)]
enum Step {
    Key(String),
    Item,
}

/// A declared property: where it sits, its schema, and whether the object
/// that holds it requires it.
struct Declared {
    tool: String,
    steps: Vec<Step>,
    schema: Value,
    required: bool,
}

impl Declared {
    /// The name the validator gives the property: `viewport.width`,
    /// `fields[0].value`.
    fn display(&self) -> String {
        let mut out = String::new();
        for step in &self.steps {
            match step {
                Step::Key(key) if out.is_empty() => out.push_str(key),
                Step::Key(key) => {
                    out.push('.');
                    out.push_str(key);
                }
                Step::Item => out.push_str("[0]"),
            }
        }
        out
    }

    fn leaf(&self) -> &str {
        self.steps
            .iter()
            .rev()
            .find_map(|step| match step {
                Step::Key(key) => Some(key.as_str()),
                Step::Item => None,
            })
            .unwrap_or("")
    }
}

fn walk(tool: &str, schema: &Value, prefix: &[Step], out: &mut Vec<Declared>) {
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (key, property) in properties {
        let mut steps = prefix.to_vec();
        steps.push(Step::Key(key.clone()));
        out.push(Declared {
            tool: tool.to_string(),
            steps: steps.clone(),
            schema: property.clone(),
            required: required.contains(&key.as_str()),
        });
        walk(tool, property, &steps, out);
        if let Some(items) = property
            .get("items")
            .filter(|items| items.get("properties").is_some())
        {
            let mut item_steps = steps.clone();
            item_steps.push(Step::Item);
            walk(tool, items, &item_steps, out);
        }
    }
}

/// Every declared property of every tool.
fn every_declared_property() -> Vec<Declared> {
    let mut out = Vec::new();
    for definition in tool_definitions() {
        let name = definition["name"].as_str().unwrap().to_string();
        walk(&name, &definition["inputSchema"], &[], &mut out);
    }
    out
}

/// A value the schema accepts, used to fill everything but the argument
/// under test.
fn sample(schema: &Value) -> Value {
    if let Some(first) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    {
        return first.clone();
    }
    let kinds = schema_types(schema);
    match kinds.first().copied().unwrap_or("string") {
        "integer" => json!(schema.get("minimum").and_then(Value::as_i64).unwrap_or(1)),
        "number" => {
            if let Some(min) = schema.get("minimum").and_then(Value::as_f64) {
                json!(min)
            } else if let Some(min) = schema.get("exclusiveMinimum").and_then(Value::as_f64) {
                json!(min + 0.5)
            } else {
                json!(0.5)
            }
        }
        "boolean" => json!(false),
        "object" => minimal(schema),
        "array" => match schema.get("items") {
            Some(items) => json!([sample(items)]),
            None => json!([]),
        },
        _ => json!("x"),
    }
}

/// The smallest arguments object a schema accepts: its required keys.
fn minimal(schema: &Value) -> Value {
    let mut object = serde_json::Map::new();
    if let (Some(required), Some(properties)) = (
        schema.get("required").and_then(Value::as_array),
        schema.get("properties").and_then(Value::as_object),
    ) {
        for key in required.iter().filter_map(Value::as_str) {
            object.insert(key.to_string(), sample(&properties[key]));
        }
    }
    Value::Object(object)
}

/// Put `value` at `steps`, creating the objects and arrays around it.
fn place(arguments: &mut Value, schema: &Value, steps: &[Step], value: Option<Value>) {
    match &steps[0] {
        Step::Key(key) => {
            let property = &schema["properties"][key.as_str()];
            let object = arguments.as_object_mut().expect("an object");
            if steps.len() == 1 {
                match value {
                    Some(value) => object.insert(key.clone(), value),
                    None => object.remove(key),
                };
                return;
            }
            let slot = object
                .entry(key.clone())
                .or_insert_with(|| sample(property));
            place(slot, property, &steps[1..], value);
        }
        Step::Item => {
            let items = &schema["items"];
            let array = arguments.as_array_mut().expect("an array");
            if array.is_empty() {
                array.push(sample(items));
            }
            place(&mut array[0], items, &steps[1..], value);
        }
    }
}

/// The arguments of a call that is valid except at `property`.
fn arguments_with(property: &Declared, value: Option<Value>) -> Value {
    let schema = tool_schema(&property.tool);
    let mut arguments = minimal(schema);
    place(&mut arguments, schema, &property.steps, value);
    arguments
}

async fn call(tool: &str, arguments: &Value) -> (Result<ToolResult, McpError>, bool) {
    let handle: SessionHandle = Arc::new(Mutex::new(SessionManager::new()));
    let result = call_tool(tool, arguments, &handle, &SessionConfig::default()).await;
    let launched = !handle.lock().await.is_none();
    (result, launched)
}

/// Assert a call was refused as invalid params before a browser was started,
/// with a message carrying every fragment.
async fn assert_refused(tool: &str, arguments: &Value, fragments: &[&str]) -> String {
    let (result, launched) = call(tool, arguments).await;
    assert!(
        !launched,
        "{tool} {arguments}: a refused call must not launch a browser"
    );
    let message = match result {
        Err(McpError::InvalidParams(message)) => message,
        other => panic!("{tool} {arguments}: expected invalid params, got {other:?}"),
    };
    for fragment in fragments {
        assert!(
            message.contains(fragment),
            "{tool} {arguments}: the message must contain {fragment:?}: {message}"
        );
    }
    message
}

/// The JSON values of every kind, for the wrong-type sweep.
fn one_of_each_kind() -> Vec<Value> {
    vec![
        json!("wrong"),
        json!(7),
        json!(1.5),
        json!(true),
        json!({"k": 1}),
        json!([1]),
    ]
}

/// The rendering of a value the message must carry, or `None` when the key
/// is one whose value is withheld.
fn echoed(leaf: &str, value: &Value) -> Option<String> {
    let withheld = ["password", "username", "http_auth", "value", "headers"];
    (!withheld.contains(&leaf)).then(|| value.to_string())
}

#[tokio::test]
async fn every_declared_argument_refuses_every_wrong_type() {
    let mut cases = 0;
    for property in every_declared_property() {
        let kinds = schema_types(&property.schema);
        assert!(
            !kinds.is_empty(),
            "{}.{} declares no type, so no wrong type can be refused",
            property.tool,
            property.display()
        );
        for value in one_of_each_kind() {
            if kinds.iter().any(|kind| matches_type(kind, &value)) {
                continue;
            }
            let arguments = arguments_with(&property, Some(value.clone()));
            let name = format!("'{}'", property.display());
            let message = assert_refused(&property.tool, &arguments, &[&name, "must be"]).await;
            match echoed(property.leaf(), &value) {
                Some(rendered) => assert!(
                    message.contains(&rendered),
                    "{}: the message must echo {rendered}: {message}",
                    property.tool
                ),
                None => assert!(
                    message.contains("(value withheld)"),
                    "{}: a secret must not be echoed: {message}",
                    property.tool
                ),
            }
            cases += 1;
        }
    }
    eprintln!("wrong-type cases: {cases}");
    assert!(cases > 500, "the sweep ran {cases} cases");
}

#[tokio::test]
async fn a_null_is_refused_where_required_and_read_as_absent_elsewhere() {
    let (mut refused, mut accepted) = (0, 0);
    for property in every_declared_property() {
        let arguments = arguments_with(&property, Some(Value::Null));
        let name = format!("'{}'", property.display());
        if property.required {
            assert_refused(&property.tool, &arguments, &[&name, "got null"]).await;
            refused += 1;
        } else {
            assert!(
                validate_tool_arguments(&property.tool, &arguments).is_ok(),
                "{} {arguments}: an optional null reads as absent",
                property.tool
            );
            accepted += 1;
        }
    }
    eprintln!("null cases: {refused} refused, {accepted} read as absent");
    assert!(refused > 0 && accepted > 0);
}

#[tokio::test]
async fn an_absent_required_argument_is_named() {
    let mut cases = 0;
    for property in every_declared_property().into_iter().filter(|p| p.required) {
        let arguments = arguments_with(&property, None);
        let missing = format!("missing required '{}'", property.display());
        assert_refused(&property.tool, &arguments, &[&missing]).await;
        cases += 1;
    }
    eprintln!("absent-required cases: {cases}");
    assert!(cases > 0);
}

#[test]
fn an_absent_optional_argument_is_accepted() {
    for definition in tool_definitions() {
        let name = definition["name"].as_str().unwrap();
        let arguments = minimal(&definition["inputSchema"]);
        assert!(
            validate_tool_arguments(name, &arguments).is_ok(),
            "{name}: the required keys alone must validate: {arguments}"
        );
    }
}

#[tokio::test]
async fn every_closed_set_refuses_an_unknown_member() {
    let mut cases = 0;
    for property in every_declared_property() {
        if property.schema.get("enum").is_none() {
            continue;
        }
        let value = json!("not-a-member");
        let arguments = arguments_with(&property, Some(value));
        let name = format!("'{}'", property.display());
        assert_refused(
            &property.tool,
            &arguments,
            &[&name, "must be one of", "\"not-a-member\""],
        )
        .await;
        cases += 1;
    }
    eprintln!("unknown-member cases: {cases}");
    assert!(cases > 20);
}

#[tokio::test]
async fn every_bound_refuses_the_value_past_it_and_keeps_the_value_on_it() {
    let mut cases = 0;
    for property in every_declared_property() {
        let integer = schema_types(&property.schema).contains(&"integer");
        let step = if integer { 1.0 } else { 0.5 };
        let number = |n: f64| {
            if integer {
                json!(n as i64)
            } else {
                json!(n)
            }
        };
        let bound = |key: &str| property.schema.get(key).and_then(Value::as_f64);
        let mut outside = Vec::new();
        let mut inside = Vec::new();
        if let Some(min) = bound("minimum") {
            outside.push(number(min - step));
            inside.push(number(min));
        }
        if let Some(max) = bound("maximum") {
            outside.push(number(max + step));
            inside.push(number(max));
        }
        if let Some(min) = bound("exclusiveMinimum") {
            outside.push(number(min));
            inside.push(number(min + step));
        }
        if let Some(max) = bound("exclusiveMaximum") {
            outside.push(number(max));
            inside.push(number(max - step));
        }
        for value in outside {
            let arguments = arguments_with(&property, Some(value.clone()));
            let name = format!("'{}'", property.display());
            let rendered = value.to_string();
            assert_refused(&property.tool, &arguments, &[&name, &rendered]).await;
            cases += 1;
        }
        for value in inside {
            let arguments = arguments_with(&property, Some(value.clone()));
            assert!(
                validate_tool_arguments(&property.tool, &arguments).is_ok(),
                "{} {arguments}: a value on the bound must be accepted",
                property.tool
            );
        }
    }
    eprintln!("out-of-range cases: {cases}");
    assert!(cases > 40);
}

#[test]
fn every_integer_has_a_maximum() {
    for property in every_declared_property() {
        if schema_types(&property.schema).contains(&"integer") {
            assert!(
                property.schema.get("maximum").is_some(),
                "{}.{} is an integer without a maximum",
                property.tool,
                property.display()
            );
        }
    }
}

/// The arguments the census named, one case per failure mode, through the
/// real entry point.
#[tokio::test]
async fn the_census_arguments_refuse_each_failure_mode() {
    let url = "https://example.com";
    let cases: Vec<(&str, Value, Vec<&str>)> = vec![
        // filename: declared on both tree tools, typed, and checked before a
        // browser is started.
        (
            "browser_snapshot",
            json!({"filename": 5}),
            vec!["'filename' must be a string", "got a number 5"],
        ),
        (
            "browser_snapshot",
            json!({"filename": "../escape"}),
            vec!["'filename'"],
        ),
        (
            "browser_open",
            json!({"url": url, "filename": ["a"]}),
            vec!["'filename' must be a string", "got an array"],
        ),
        (
            "browser_open",
            json!({"url": url, "filename": "a/b"}),
            vec!["'filename'"],
        ),
        // http_auth: declared, typed, both fields required and non-empty,
        // and never echoed.
        (
            "browser_open",
            json!({"url": url, "http_auth": "user:pass"}),
            vec!["'http_auth' must be an object", "(value withheld)"],
        ),
        (
            "browser_open",
            json!({"url": url, "http_auth": {"username": 5, "password": "p"}}),
            vec!["'http_auth.username' must be a string", "(value withheld)"],
        ),
        (
            "browser_open",
            json!({"url": url, "http_auth": {"username": "u", "password": 1234}}),
            vec!["'http_auth.password' must be a string", "(value withheld)"],
        ),
        (
            "browser_open",
            json!({"url": url, "http_auth": {"username": "u"}}),
            vec!["missing required 'http_auth.password'"],
        ),
        (
            "browser_open",
            json!({"url": url, "http_auth": {"username": "u", "password": null}}),
            vec!["'http_auth.password'", "got null"],
        ),
        (
            "browser_open",
            json!({"url": url, "http_auth": {"username": "", "password": "p"}}),
            vec!["'http_auth' needs a 'username' and a 'password'"],
        ),
        // Timeouts: a value past the ceiling the handler would cut it to.
        (
            "browser_screenshot",
            json!({"timeout_ms": 60001}),
            vec![
                "'timeout_ms' must be at least 0 and at most 60000",
                "got 60001",
            ],
        ),
        (
            "browser_pdf",
            json!({"name": "a", "timeout_ms": 60001}),
            vec!["'timeout_ms'", "at most 60000"],
        ),
        (
            "browser_downloads",
            json!({"timeout_ms": 20001}),
            vec!["'timeout_ms'", "at most 20000"],
        ),
        (
            "browser_wait_for",
            json!({"text": "a", "timeout_ms": 30001}),
            vec!["'timeout_ms'", "at most 30000"],
        ),
        (
            "browser_wait_for",
            json!({"network_idle_ms": 600001}),
            vec!["'network_idle_ms'", "at most 600000"],
        ),
        (
            "browser_wait_for",
            json!({"text": "a", "timeout_ms": "slow"}),
            vec!["'timeout_ms' must be an integer", "\"slow\""],
        ),
        // HTTP status.
        (
            "browser_route",
            json!({"action": "add", "url_pattern": "*", "status": 99}),
            vec!["'status' must be at least 100 and at most 599", "got 99"],
        ),
        (
            "browser_route",
            json!({"action": "add", "url_pattern": "*", "status": 600}),
            vec!["'status'", "got 600"],
        ),
        (
            "browser_route",
            json!({"action": "add", "url_pattern": "*", "status": "200"}),
            vec!["'status' must be an integer", "\"200\""],
        ),
        // Touch points.
        (
            "browser_emulate",
            json!({"touch": true, "max_touch_points": 0}),
            vec!["'max_touch_points'", "got 0"],
        ),
        (
            "browser_emulate",
            json!({"touch": true, "max_touch_points": 11}),
            vec!["'max_touch_points'", "got 11"],
        ),
        // Viewport.
        (
            "browser_emulate",
            json!({"viewport": {"width": 0, "height": 600}}),
            vec!["'viewport.width'", "got 0"],
        ),
        (
            "browser_emulate",
            json!({"viewport": {"width": 800, "height": 16385}}),
            vec!["'viewport.height'", "got 16385"],
        ),
        (
            "browser_emulate",
            json!({"viewport": {"width": 800.5, "height": 600}}),
            vec!["'viewport.width' must be an integer", "800.5"],
        ),
        (
            "browser_emulate",
            json!({"viewport": {"width": 800, "height": 600, "device_scale_factor": 0}}),
            vec![
                "'viewport.device_scale_factor' must be greater than 0",
                "got 0",
            ],
        ),
        (
            "browser_emulate",
            json!({"viewport": {"width": 800, "height": 600, "device_scale_factor": -1}}),
            vec!["'viewport.device_scale_factor'", "got -1"],
        ),
        (
            "browser_emulate",
            json!({"viewport": {"width": 800, "height": 600, "device_scale_factor": 10.5}}),
            vec!["'viewport.device_scale_factor'", "got 10.5"],
        ),
        (
            "browser_emulate",
            json!({"viewport": {"width": 800}}),
            vec!["missing required 'viewport.height'"],
        ),
        (
            "browser_emulate",
            json!({"viewport": null}),
            vec!["'viewport' must be an object; omit the key"],
        ),
        // Geolocation.
        (
            "browser_emulate",
            json!({"geolocation": {"latitude": 90.5, "longitude": 0}}),
            vec![
                "'geolocation.latitude' must be at least -90 and at most 90",
                "got 90.5",
            ],
        ),
        (
            "browser_emulate",
            json!({"geolocation": {"latitude": -90.5, "longitude": 0}}),
            vec!["'geolocation.latitude'", "got -90.5"],
        ),
        (
            "browser_emulate",
            json!({"geolocation": {"latitude": 0, "longitude": 180.5}}),
            vec![
                "'geolocation.longitude' must be at least -180 and at most 180",
                "got 180.5",
            ],
        ),
        (
            "browser_emulate",
            json!({"geolocation": {"latitude": 0, "longitude": -181}}),
            vec!["'geolocation.longitude'", "got -181"],
        ),
        (
            "browser_emulate",
            json!({"geolocation": {"latitude": 0, "longitude": 0, "accuracy": -1}}),
            vec!["'geolocation.accuracy'", "got -1"],
        ),
        (
            "browser_emulate",
            json!({"geolocation": {"latitude": "north", "longitude": 0}}),
            vec!["'geolocation.latitude' must be a number", "\"north\""],
        ),
        // Closed sets.
        (
            "browser_emulate",
            json!({"permissions": {"grants": ["camra"]}}),
            vec!["'permissions.grants[0]' must be one of", "\"camra\""],
        ),
        (
            "browser_open",
            json!({"url": url, "tree_format": "yaml"}),
            vec!["'tree_format' must be one of text, compact", "\"yaml\""],
        ),
        (
            "browser_open",
            json!({"url": url, "resource_policy": "everything"}),
            vec!["'resource_policy' must be one of", "\"everything\""],
        ),
        // browser_verify's regex is a boolean for a text check and a pattern
        // for a value check, and nothing else.
        (
            "browser_verify",
            json!({"checks": [{"kind": "text_visible", "text": "a", "regex": 7}]}),
            vec![
                "'checks[0].regex' must be a boolean or a string",
                "got a number 7",
            ],
        ),
        // Booleans and strings the strict helpers read.
        (
            "browser_snapshot",
            json!({"geometry": "yes"}),
            vec!["'geometry' must be a boolean", "got a string \"yes\""],
        ),
        (
            "browser_act",
            json!({"action": "fill", "action_id": 1, "value": 5}),
            vec!["'value' must be a string", "(value withheld)"],
        ),
        (
            "browser_cookies",
            json!({"action": "set", "secure": "true"}),
            vec!["'secure' must be a boolean", "\"true\""],
        ),
    ];
    for (tool, arguments, fragments) in &cases {
        assert_refused(tool, arguments, fragments).await;
    }
    eprintln!("census cases: {}", cases.len());
}

/// The strict helpers, called on their own, refuse a wrong type with the key
/// and the value, read `null` and absent as "not given", and never fall back
/// to a default for a value they could not read.
#[test]
fn the_strict_helpers_refuse_a_wrong_type_and_read_null_as_absent() {
    let wrong = json!({"geometry": "yes", "filename": 5, "target": -1, "max_depth": "3"});
    let args = Args::of("browser_snapshot", &wrong);
    let error = arg_bool(&args, "geometry").expect_err("a string is not a boolean");
    assert!(
        error
            .to_string()
            .contains("'geometry' must be a boolean, got a string \"yes\""),
        "{error}"
    );
    let error = arg_opt_bool(&args, "geometry").expect_err("a string is not a boolean");
    assert!(error.to_string().contains("'geometry'"), "{error}");
    let error = arg_opt_string(&args, "filename").expect_err("a number is not a string");
    assert!(
        error
            .to_string()
            .contains("'filename' must be a string, got a number 5"),
        "{error}"
    );
    let error = arg_opt_u32(&args, "target").expect_err("a negative id");
    assert!(
        error.to_string().contains("'target'") && error.to_string().contains("-1"),
        "{error}"
    );
    let error = arg_opt_u32(&args, "max_depth").expect_err("a string is not a depth");
    assert!(
        error.to_string().contains("'max_depth'") && error.to_string().contains("\"3\""),
        "{error}"
    );

    for given in [
        json!({}),
        json!({"geometry": null, "filename": null, "target": null}),
    ] {
        let args = Args::of("browser_snapshot", &given);
        assert!(!arg_bool(&args, "geometry").unwrap());
        assert_eq!(arg_opt_bool(&args, "geometry").unwrap(), None);
        assert_eq!(arg_opt_string(&args, "filename").unwrap(), None);
        assert_eq!(arg_opt_u32(&args, "target").unwrap(), None);
    }

    let given = json!({"url": 7, "text_only": "yes", "resource_policy": 3});
    let args = Args::of("browser_open", &given);
    let error = arg_string(&args, "url").expect_err("a number is not a URL");
    assert!(
        error
            .to_string()
            .contains("'url' must be a string, got a number 7"),
        "{error}"
    );
    let config = EngineSessionConfig::default();
    let error = arg_resource_policy(&args, &config).expect_err("a policy must be a string");
    assert!(error.to_string().contains("'resource_policy'"), "{error}");
    let given = json!({"text_only": "yes"});
    let error = arg_resource_policy(&Args::of("browser_open", &given), &config)
        .expect_err("a legacy flag must be a boolean");
    assert!(error.to_string().contains("'text_only'"), "{error}");

    let given = json!({"selector": "#a", "exact": "no"});
    let error = arg_target(&Args::of("browser_act", &given), None).map(|_| ());
    assert!(error.is_ok(), "exact is only read with a role target");
    let given = json!({"role": "button", "name": "Go", "exact": "no"});
    let error =
        arg_target(&Args::of("browser_act", &given), None).expect_err("exact must be a boolean");
    assert!(
        error.to_string().contains("'exact' must be a boolean"),
        "{error}"
    );
}

#[test]
fn a_nested_read_names_the_whole_path() {
    let given = json!({"viewport": {"width": "800", "height": 600}});
    let args = Args::of("browser_emulate", &given);
    let viewport = args.object("viewport").unwrap().expect("a viewport");
    let error = arg_opt_u64(&viewport, "width").expect_err("a string width");
    assert!(error.to_string().contains("'viewport.width'"), "{error}");
    let given = json!({"fields": [{"value": "a"}, {"value": 7}]});
    let args = Args::of("browser_fill_form", &given);
    let items = args.items("fields").unwrap().expect("fields");
    let error = arg_string(&items[1], "value").expect_err("a number value");
    assert!(error.to_string().contains("'fields[1].value'"), "{error}");
    assert!(error.to_string().contains("(value withheld)"), "{error}");
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "does not declare")]
fn an_undeclared_read_panics_in_a_debug_build() {
    let given = json!({"http_authh": {}});
    let _ = Args::of("browser_open", &given).get("http_authh");
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "browser_emulate reads argument 'viewport.depth'")]
fn an_undeclared_nested_read_panics_in_a_debug_build() {
    let given = json!({"viewport": {"width": 1, "height": 1}});
    let viewport = Args::of("browser_emulate", &given)
        .object("viewport")
        .unwrap()
        .expect("a viewport");
    let _ = viewport.get("depth");
}

#[test]
#[cfg(not(debug_assertions))]
fn an_undeclared_read_fails_the_call_in_a_release_build() {
    let given = json!({"http_authh": {}});
    let error = Args::of("browser_open", &given)
        .get("http_authh")
        .expect_err("an undeclared key is never read");
    match error {
        McpError::Internal(message) => {
            assert!(
                message.contains("browser_open reads argument 'http_authh'"),
                "{message}"
            );
            assert!(message.contains("does not declare"), "{message}");
        }
        other => panic!("expected an internal error, got {other:?}"),
    }
    let given = json!({"viewport": {"width": 1, "height": 1}});
    let viewport = Args::of("browser_emulate", &given)
        .object("viewport")
        .unwrap()
        .expect("a viewport");
    assert!(matches!(viewport.get("depth"), Err(McpError::Internal(_))));
}

#[test]
fn every_key_the_census_found_undeclared_is_declared() {
    let open = tool_schema("browser_open");
    let auth = &open["properties"]["http_auth"];
    assert_eq!(auth["type"], "object");
    assert_eq!(auth["properties"]["username"]["type"], "string");
    assert_eq!(auth["properties"]["password"]["type"], "string");
    assert_eq!(auth["required"], json!(["username", "password"]));
    for tool in ["browser_open", "browser_snapshot"] {
        assert_eq!(
            tool_schema(tool)["properties"]["filename"]["type"],
            "string",
            "{tool}"
        );
    }
}

#[tokio::test]
async fn an_emulate_call_whose_only_knob_is_null_changes_nothing_and_says_so() {
    let (result, launched) = call("browser_emulate", &json!({"color_scheme": null})).await;
    assert!(!launched);
    let result = result.expect("a null knob is not an error");
    let text = result.content[0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("emulation unchanged"), "{text}");
}

/// A key no tool declares is refused, and the refusal names the key and the
/// tool that does not take it.
///
/// The reviewer's finding: `browser_snapshot {"targt": 1}` answered with the
/// whole page, because nothing in the tool saw the typo and the call ran with
/// the default. Silently ignoring a key is worse than refusing it: the caller
/// believes it sent something.
#[tokio::test]
async fn a_key_no_tool_declares_is_refused_before_the_browser_runs() {
    assert_refused(
        "browser_snapshot",
        &json!({"targt": 1}),
        &["unknown key 'targt'", "browser_snapshot takes", "target"],
    )
    .await;
    assert_refused(
        "browser_open",
        &json!({"url": "http://127.0.0.1:1/", "urll": "x"}),
        &["unknown key 'urll'", "browser_open takes", "url"],
    )
    .await;
    assert_refused(
        "browser_act",
        &json!({"action": "click", "action_id": 1, "tree_fromat": "compact"}),
        &["unknown key 'tree_fromat'", "browser_act takes"],
    )
    .await;
    // The tool that takes no arguments is closed too: it used to accept any
    // key and answer with the same payload whatever was sent.
    assert_refused(
        "browser_extract_markdown",
        &json!({"format": "gfm"}),
        &["unknown key 'format'", "browser_extract_markdown takes"],
    )
    .await;
}

/// Every listed tool declares that it is closed, so a client can check an
/// argument object before sending it instead of learning about the typo from
/// a refusal.
#[test]
fn every_tool_schema_is_closed_to_unknown_keys() {
    for tool in tool_definitions() {
        let name = tool["name"].as_str().unwrap_or_default();
        assert_eq!(
            tool["inputSchema"]["additionalProperties"],
            json!(false),
            "{name} must refuse a key it does not declare"
        );
    }
}

/// A tree option on a call that renders no tree is refused rather than
/// ignored.
///
/// The reviewer's finding: `browser_tabs {"action":"list","target":1}`
/// answered OK and ignored the target, so a caller had no way to tell that the
/// scope never applied.
#[tokio::test]
async fn a_tree_option_on_a_call_that_renders_no_tree_is_refused() {
    for arguments in [
        json!({"action": "list", "target": 1}),
        json!({"action": "list", "geometry": true}),
        json!({"action": "list", "max_depth": 2, "target": 1}),
    ] {
        let message = assert_refused(
            "browser_tabs",
            &arguments,
            &[
                "browser_tabs action=list",
                "cannot apply",
                "Nothing was done",
            ],
        )
        .await;
        assert!(
            message.contains("browser_snapshot"),
            "the refusal must name the tool that can scope a tree: {message}"
        );
    }
}
/// Assert a call answered with a tool-level refusal (a `ToolResult` error)
/// carrying every fragment, and that no browser was started.
async fn assert_tool_refused(tool: &str, arguments: &Value, fragments: &[&str]) -> String {
    let (result, launched) = call(tool, arguments).await;
    assert!(
        !launched,
        "{tool} {arguments}: a refused call must not launch a browser"
    );
    let result = result.unwrap_or_else(|error| panic!("{tool} {arguments}: {error}"));
    let text = result
        .content
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        result.is_error,
        Some(true),
        "{tool} {arguments}: expected a refusal, got {text:?}"
    );
    for fragment in fragments {
        assert!(
            text.contains(fragment),
            "{tool} {arguments}: the refusal must contain {fragment:?}: {text}"
        );
    }
    text
}

/// A key inside a nested object that the tool does not declare is refused.
///
/// The top level has been closed on all 25 tools since fix 04, but a typo
/// inside `fields[0]` was accepted and ignored.
#[tokio::test]
async fn a_nested_key_a_tool_does_not_declare_is_refused() {
    let message = assert_refused(
        "browser_fill_form",
        &json!({"fields": [{"action_id": 3, "value": "v", "valu": "x"}]}),
        &["unknown key 'valu'", "fields[0]", "value"],
    )
    .await;
    assert!(message.contains("takes"), "{message}");

    assert_refused(
        "browser_open",
        &json!({"url": "https://x.test", "http_auth": {"username": "u", "password": "p", "realm": "r"}}),
        &["unknown key 'realm'", "http_auth"],
    )
    .await;

    assert_refused(
        "browser_emulate",
        &json!({"viewport": {"width": 800, "height": 600, "density": 2}}),
        &["unknown key 'density'", "viewport"],
    )
    .await;

    assert_refused(
        "browser_verify",
        &json!({"checks": [{"kind": "visible", "action_id": 1, "visble": true}]}),
        &["unknown key 'visble'", "checks[0]"],
    )
    .await;
}

/// Every declared nested key is still accepted, so the refusal is not blanket.
#[tokio::test]
async fn every_declared_nested_key_is_still_accepted() {
    for (tool, arguments) in [
        (
            "browser_fill_form",
            json!({"fields": [{"role": "textbox", "name": "N", "exact": false, "value": "v"}]}),
        ),
        (
            "browser_open",
            json!({"url": "https://x.test", "http_auth": {"username": "u", "password": "p"}}),
        ),
        (
            "browser_emulate",
            json!({"viewport": {"width": 800, "height": 600, "device_scale_factor": 1.0, "mobile": false}, "geolocation": {"latitude": 1.0, "longitude": 2.0, "accuracy": 5.0}, "permissions": {"grants": ["geolocation"], "origin": "https://x.test"}}),
        ),
        (
            "browser_verify",
            json!({"checks": [{"kind": "value", "action_id": 1, "equals": "x", "contains": "x", "non_empty": true, "regex": "x", "exact": true}]}),
        ),
    ] {
        super::validate_tool_arguments(tool, &arguments)
            .unwrap_or_else(|error| panic!("{tool} must accept its own declared keys: {error}"));
    }
}
/// `browser_console.level` is an enum, so a misspelling is not read as "no
/// console errors".
#[tokio::test]
async fn a_console_level_outside_the_enum_is_refused() {
    let message = assert_refused(
        "browser_console",
        &json!({"action": "list", "level": "eror"}),
        &["'level' must be one of", "warning", "exception"],
    )
    .await;
    assert!(message.contains("eror"), "{message}");
    for level in ["log", "warning", "error", "info", "debug", "exception"] {
        let (result, _) = call(
            "browser_console",
            &json!({"action": "list", "level": level}),
        )
        .await;
        if let Err(McpError::InvalidParams(message)) = result {
            panic!("{level} must be a valid level: {message}");
        }
    }
}
/// A parameter that only one action can use is refused for the others,
/// instead of being accepted and ignored.
#[tokio::test]
async fn an_inert_action_parameter_is_refused_by_name() {
    assert_tool_refused(
        "browser_act",
        &json!({"action": "hover", "action_id": 1, "target_action_id": 5}),
        &["target_action_id", "drag_and_drop", "Nothing was done"],
    )
    .await;
    assert_tool_refused(
        "browser_navigate",
        &json!({"action": "back", "ignore_cache": true}),
        &["ignore_cache", "reload", "Nothing was done"],
    )
    .await;
}
/// A scroll with no direction used to mean "down" without saying so.
#[tokio::test]
async fn a_scroll_without_a_direction_is_refused() {
    assert_tool_refused(
        "browser_act",
        &json!({"action": "scroll", "value": ""}),
        &["scroll requires 'value'", "Nothing was done"],
    )
    .await;
    assert_tool_refused(
        "browser_act",
        &json!({"action": "scroll", "value": "sideways"}),
        &["invalid scroll direction", "up|down|left|right"],
    )
    .await;
}
