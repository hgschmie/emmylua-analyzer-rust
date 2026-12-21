use crate::check::test::{check_source, check_source_with_emmyrc};
use crate::{DiagnosticCode, Emmyrc};

const CODE: DiagnosticCode = DiagnosticCode::UnknownVariableType;

fn warnings(source: &str) -> Vec<usize> {
    let mut config = Emmyrc::default();
    config.diagnostics.enables.push(CODE);
    check_source_with_emmyrc(source, config)
        .into_iter()
        .filter(|d| d.code == CODE)
        .map(|d| usize::from(d.range.start()))
        .collect()
}

#[test]
fn opt_in_reports_the_first_unknown_read_per_binding() {
    let source = r#"
local function f(input)
    local value = input
    print(value)
    do
        local value = input
        print(value.x)
    end
    print(value)
end
"#;
    assert!(check_source(source).iter().all(|d| d.code != CODE));
    assert_eq!(
        warnings(source),
        [
            source.find("value)").unwrap(),
            source.find("value.x").unwrap()
        ]
    );
}

#[test]
fn reads_follow_assignments_but_writes_do_not_warn() {
    let source = r#"
local function f(input)
    local later
    later = 12
    print(later)
    local value = input
    value = input
    local copy = value
    print(copy)
end
"#;
    assert_eq!(
        warnings(source),
        [
            source.rfind("value").unwrap(),
            source.rfind("copy").unwrap()
        ]
    );
}

#[test]
fn loop_variable_and_indexed_assignment_receiver_are_reads() {
    let source = r#"
local function f(iter)
    for _, child in iter do
        child.name = 'tab'
        print(child.type)
    end
end
"#;
    assert_eq!(warnings(source), [source.find("child.name").unwrap()]);
}

#[test]
fn skips_parameters_globals_ignored_names_and_known_types() {
    let source = r#"
local function f(param)
    local _ignored = param
    ---@type any
    local dynamic = param
    ---@type string?
    local optional
    ---@type integer|unknown
    local mixed
    local value = 1
    print(param, _ignored, dynamic, optional, mixed, value, missing)
end
"#;
    assert_eq!(warnings(source), Vec::<usize>::new());
}

#[test]
fn suppressed_read_does_not_hide_a_later_read() {
    let source = r#"
local function f(input)
    local item = input
    ---@diagnostic disable-next-line: unknown-variable-type
    print(item)
    print(item)
end
"#;
    assert_eq!(warnings(source), [source.rfind("item").unwrap()]);
}

#[test]
fn cast_before_read_and_function_definition_are_not_unknown_reads() {
    let source = r#"
local function f(input)
    local item = input
    ---@cast item string
    print(item)
    local cast_only = input
    ---@cast cast_only string
    local empty
    print(empty)
    local run
    function run() end
    run()
end
"#;
    assert_eq!(warnings(source), Vec::<usize>::new());
}

#[test]
fn first_read_in_a_closure_precedes_a_later_outer_read() {
    let source = r#"
local function f(input)
    local value = input
    local function get() return value end
    print(value)
    return get
end
"#;
    assert_eq!(warnings(source), [source.find("value end").unwrap()]);
}

#[test]
fn self_assignment_and_field_function_definition_read_the_local() {
    let source = r#"
local function f(input)
    local value = input
    value = value
    local owner = input
    function owner.run() end
    local receiver = input
    function receiver:run() end
    local function g() end
    g()
    for i = 1, 10 do print(i) end
end
"#;
    assert_eq!(
        warnings(source),
        [
            source.rfind("value").unwrap(),
            source.find("owner.run").unwrap(),
            source.find("receiver:run").unwrap()
        ]
    );
}

#[test]
fn enabling_the_rule_preserves_existing_diagnostics() {
    let source = r#"
---@param n integer
local function consume(n) print(n) end
local function f(input)
    local value = input
    consume(value)
    consume("wrong")
end
return f
"#;
    let existing = check_source(source);
    assert!(
        existing
            .iter()
            .any(|d| d.code == DiagnosticCode::ParamTypeMismatch)
    );
    let mut config = Emmyrc::default();
    config.diagnostics.enables.push(CODE);
    let mut enabled = check_source_with_emmyrc(source, config);
    assert!(enabled.iter().any(|d| d.code == CODE));
    enabled.retain(|d| d.code != CODE);
    assert_eq!(enabled.len(), existing.len());
    for (actual, expected) in enabled.iter().zip(&existing) {
        assert_eq!(actual.code, expected.code);
        assert_eq!(actual.range, expected.range);
        assert_eq!(actual.message, expected.message);
        assert_eq!(actual.severity, expected.severity);
    }
}

#[test]
fn multi_assignment_targets_are_skipped_until_read() {
    let source = r#"
local function f(input)
    local count, value = 0, input
    count, value = 1, input
    print(count, value)
end
"#;
    assert_eq!(warnings(source), [source.rfind("value").unwrap()]);
}

#[test]
fn known_read_on_one_branch_does_not_hide_unknown_read_on_another() {
    let source = r#"
local function f(input, flag)
    local value = input
    if flag then
        value = "known"
        print(value)
    else
        print(value)
    end
end
"#;
    assert_eq!(warnings(source), [source.rfind("value").unwrap()]);
}

#[test]
fn complex_type_does_not_hide_a_later_unknown_read() {
    let source = r#"
---@alias Input<T> Filter<Input<T[]>>
---@alias Filter<T> T extends string and T or T[]
---@param value table<string, Input<string>>
local function accept(value) return value end
accept({name = {}})
local function f(input)
    local later = input
    return later
end
return f
"#;
    let mut config = Emmyrc::default();
    config.diagnostics.enables.push(CODE);
    let diagnostics = check_source_with_emmyrc(source, config);
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::TypeComplexity)
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == CODE
                && usize::from(d.range.start()) == source.rfind("later").unwrap())
    );
}

#[test]
fn compound_assignment_reads_its_target() {
    let source = r#"
local function f(input)
    local value = input
    value += 1
end
"#;
    let mut config = Emmyrc::default();
    config.runtime.nonstandard_symbol = serde_json::from_str(r#"["+="]"#).unwrap();
    config.diagnostics.enables.push(CODE);
    let diagnostics = check_source_with_emmyrc(source, config);
    assert!(
        diagnostics
            .iter()
            .all(|d| d.code != DiagnosticCode::SyntaxError)
    );
    let reads: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.code == CODE)
        .map(|d| usize::from(d.range.start()))
        .collect();
    assert_eq!(reads, [source.find("value +=").unwrap()]);
}

#[test]
fn file_disable_suppresses_the_rule() {
    let source = r#"
---@diagnostic disable: unknown-variable-type
local function f(input)
    local value = input
    return value
end
"#;
    assert!(warnings(source).is_empty());
}
