#[cfg(test)]
mod test {
    use std::{ops::Deref, sync::Arc};

    use crate::{DiagnosticCode, VirtualWorkspace};

    #[test]
    fn typed_dictionary_writes_check_the_key_type() {
        let source = r#"
            ---@param map table<string, number>
            ---@param invalid integer
            ---@param valid string
            local function update(map, invalid, valid)
                map[invalid] = 1
                map[valid] = 2
                map.new_key = 3
            end
        "#;
        let diagnostics = crate::check::test::check_source(source);
        let mut undefined = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::UndefinedField);
        let diagnostic = undefined.next().expect("incompatible dictionary key");
        assert_eq!(
            &source[usize::from(diagnostic.range.start())..usize::from(diagnostic.range.end())],
            "invalid"
        );
        assert!(undefined.next().is_none(), "{diagnostics:#?}");
    }

    #[test]
    fn class_field_and_method_definitions_are_valid_writes() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@class DictionaryWriter
            local Writer = {}
            Writer.count = 1
            function Writer:clear()
                self.count = 0
                self.last_key = nil
            end
            ---@version 5.1
            function Writer:legacy() end
            "#
        ));
    }

    #[test]
    fn test_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias std.NotNull<T> T - ?

                ---@generic V
                ---@param t {[any]: V}
                ---@return fun(tbl: any):int, std.NotNull<V>
                function ipairs(t) end

                ---@type {[integer]: string|table}
                local a = {}

                for i, extendsName in ipairs(a) do
                    print(extendsName.a)
                end
            "#
        ));
    }

    #[test]
    fn test() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class diagnostic.test3
                ---@field private a number

                ---@type diagnostic.test3
                local test = {}

                local b = test.b
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class diagnostic.test3
                ---@field private a number
                local Test3 = {}

                local b = Test3.b
            "#
        ));
    }

    #[test]
    fn test_enum() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum diagnostic.enum
                local Enum = {
                    A = 1,
                }

                local enum_b = Enum["B"]
            "#
        ));
    }
    #[test]
    fn test_issue_194() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local a ---@type 'A'
            local _ = a:lower()
            "#
        ));
    }

    #[test]
    fn nullable_dictionary_read_keys_only_check_non_nil_alternatives() {
        let source = r#"
            ---@enum Status
            local Status = {
                ---@class Status.red
                red = {},
                ---@class Status.green
                green = {},
            }
            ---@alias OptionalStatus Status|nil
            ---@alias ChainedStatus OptionalStatus
            ---@alias Wrapped
            ---| OptionalStatus
            ---@alias MultiStatus
            ---| Status
            ---| nil

            ---@param colors table<Status, string>
            ---@param status Status?
            ---@param optional OptionalStatus
            ---@param mixed Status|boolean|nil
            ---@param invalid boolean?
            ---@param chained ChainedStatus
            ---@param multiline MultiStatus
            ---@param nested OptionalStatus|Status
            ---@param nested_multi MultiStatus|Status
            ---@param incompatible OptionalStatus|boolean
            local function read(colors, status, optional, mixed, invalid, chained, multiline, nested, nested_multi, incompatible)
                local enabled = colors[status] ~= 'RED'
                return enabled, colors[nil], colors[optional], colors[chained], colors[multiline],
                    colors[nested], colors[nested_multi], colors[incompatible], colors[mixed], colors[invalid]
            end

            ---@generic K: Status|nil
            ---@generic V: boolean|nil
            ---@param colors table<Status, string>
            ---@param key K
            ---@param maybe_key K?
            ---@param wrong V
            ---@param wrapped Wrapped
            local function constrained(colors, key, maybe_key, wrong, wrapped)
                return colors[key], colors[maybe_key], colors[wrong], colors[wrapped]
            end
        "#;
        for strict in [false, true] {
            let mut config = crate::Emmyrc::default();
            config.strict.table_index = strict;
            let diagnostics = crate::check::test::check_source_with_emmyrc(source, config);
            let mut keys: Vec<_> = diagnostics
                .iter()
                .filter(|d| d.code == DiagnosticCode::UndefinedField)
                .map(|d| &source[usize::from(d.range.start())..usize::from(d.range.end())])
                .collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                ["incompatible", "invalid", "mixed", "wrong"],
                "{diagnostics:#?}"
            );
        }
    }

    #[test]
    fn nullable_dictionary_read_keys_preserve_generic_and_alias_checks() {
        let source = r#"
            ---@alias A "x"
            ---@alias B "y"
            ---@generic T
            ---@param entries table<string, integer>
            ---@param key T
            ---@param maybe T?
            ---@param aliases A|B
            local function read(entries, key, maybe, aliases)
                return entries[key], entries[maybe], entries[aliases]
            end
            ---@alias Id string|integer
            ---@param values table<Id, string>
            ---@param id Id
            ---@param optional Id?
            ---@param empty never
            local function lookup(values, id, optional, empty)
                return values[id], values[optional], values[empty]
            end
            ---@generic S: string|nil
            ---@param entries table<string, integer>
            ---@param key S
            local function constrained(entries, key)
                return entries[key]
            end
            "#;
        let diagnostics = crate::check::test::check_source(source);
        let undefined: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::UndefinedField)
            .collect();
        assert!(undefined.is_empty(), "{undefined:#?}");
    }

    #[test]
    fn nullable_dictionary_read_keys_preserve_assignment_value_errors() {
        let source = r#"
            ---@param entries table<string, integer>
            ---@param key nil
            ---@param maybe string?
            local function check(entries, key, maybe)
                local value = entries[key]
                entries[key] = 1
                entries[maybe] = 2
                entries[maybe] = "bad"
                return value
            end
        "#;
        let diagnostics = crate::check::test::check_source(source);
        // For a string? key the assignment checker validates the value for the
        // string case. For a nil-only key it rejects any non-nil value.
        let mut mismatches: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::AssignTypeMismatch)
            .map(|d| &source[usize::from(d.range.start())..usize::from(d.range.end())])
            .collect();
        mismatches.sort_unstable();
        assert_eq!(mismatches, [r#""bad""#, "1"], "{diagnostics:#?}");
    }

    #[test]
    fn test_issue_917() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias Required917<T> { [K in keyof T]: T[K]; }

                ---@alias SomeMap917 { some_int?: integer, some_str?: string }

                ---@type Required917<SomeMap917>
                local a

                local _ = a.some_int
            "#
        ));
    }

    #[test]
    fn test_adjacent_alias_generic_scope_for_mapped_type() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            r#"
                ---@alias AA<T> true
                ---@alias FakePartial<T> {[P in keyof T]?: T[P]; }

                ---@type FakePartial<{[1]:boolean}>
                local tmp
                tmp[1] = nil
            "#
        ));
    }

    #[test]
    fn test_any_key() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class LogicalOperators
                local logicalOperators <const> = {}

                ---@param key any
                local function test(key)
                    print(logicalOperators[key])
                end
            "#
        ));
    }

    #[test]
    fn test_class_key_to_class_key() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                --- @type table<string, integer>
                local FUNS = {}

                ---@class D10.AAA

                ---@type D10.AAA
                local Test1

                local a = FUNS[Test1]
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@generic K, V
                ---@param t table<K, V> | V[] | {[K]: V}
                ---@return fun(tbl: any):K, std.NotNull<V>
                local function pairs(t) end

                ---@class D11.AAA
                ---@field name string
                ---@field key string
                local AAA = {}

                ---@type D11.AAA
                local a

                for k, v in pairs(AAA) do
                    if not a[k] then
                        -- a[k] = v
                    end
                end
            "#
        ));
    }

    #[test]
    fn test_2() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                local function sortCallbackOfIndex()
                    ---@type table<string, integer>
                    local indexMap = {}
                    return function(v)
                        return -indexMap[v]
                    end
                end
            "#
        ));
    }

    #[test]
    fn test_index_key_define() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                local Flags = {
                    A = {},
                }

                ---@class (constructor) RefImpl
                local a = {
                    [Flags.A] = true,
                }

                print(a[Flags.A])
            "#
        ));
    }

    #[test]
    fn test_issue_292() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            --- @type {head:string}[]?
            local b
            ---@diagnostic disable-next-line: need-check-nil
            _ = b[1].head == 'b'
            "#
        ));
    }

    #[test]
    fn test_issue_317() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                --- @class A
                --- @field [string] string
                --- @field [integer] integer
                local foo = {}

                local bar = foo[1]
            "#
        ));
    }

    #[test]
    fn test_issue_345() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                --- @class C
                --- @field a string
                --- @field b string

                local scope --- @type 'a'|'b'

                local m --- @type C

                a = m[scope]
        "#
        ));
        let ty = ws.expr_ty("a");
        let expected = ws.ty("string");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_index_key_by_string() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum (key) K1
            local apiAlias = {
                Unit         = 'unit_entity',
            }

            ---@type string?
            local cls
            local a = apiAlias[cls]
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum (key) K2
            local apiAlias = {
                Unit         = 'unit_entity',
            }

            ---@type string?
            local cls
            local a = apiAlias["1" .. cls]
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum K3
            local apiAlias = {
                Unit         = 'unit_entity',
            }

            ---@type string?
            local cls
            local a = apiAlias["Unit1"]
        "#
        ));
    }

    #[test]
    fn test_unknown_type() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                local function test(...)
                    local args = { ... }
                    local a = args[1]
                end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            r#"
                local function test(...)
                    local args = { ... }
                    args[1] = 1
                end
        "#
        ));
    }

    #[test]
    fn test_g() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                print(_G['game_lua_files'])
        "#
        ));
    }

    #[test]
    fn test_def() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            r#"
                ---@class ECABind
                Bind = {}

                ---@class ECAFunction
                ---@field call_name string
                local M = {}

                ---@param func function
                function M:call(func)
                    Bind[self.call_name] = function(...)
                        return
                    end
                end
        "#
        ));
    }

    #[test]
    fn test_enum_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum (key) UnitAttr
                local UnitAttr = {
                    ['hp_cur'] = 'hp_cur',
                    ['mp_cur'] = 1,
                }

                ---@param name UnitAttr
                local function get(name)
                    local a = UnitAttr[name]
                end
        "#
        ));
    }

    #[test]
    fn test_enum_2() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum AbilityType
            local AbilityType = {
                HIDE    = 0,
                NORMAL  = 1,
                ['隐藏'] = 0,
                ['普通'] = 1,
            }

            ---@alias AbilityTypeAlias
            ---| '隐藏'
            ---| '普通'


            ---@param name AbilityType | AbilityTypeAlias
            local function get(name)
                local a = AbilityType[name]
            end
        "#
        ));
    }

    #[test]
    fn test_enum_3() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum (key) PlayerAttr
            local PlayerAttr = {}

            ---@param key PlayerAttr
            local function add(key)
                local a = PlayerAttr[key]
            end
        "#
        ));
    }

    #[test]
    fn test_enum_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum EA
                A = {
                    ['GAME_INIT'] = "ET_GAME_INIT",
                }

                ---@enum EB
                B = {
                    ['GAME_PAUSE'] = "ET_GAME_PAUSE",
                }

                ---@alias EventName EA | EB

                ---@class Event
                local event = {}
                event.ET_GAME_INIT = {}
                event.ET_GAME_PAUSE = {}


                ---@param name EventName
                local function test(name)
                    local a = event[name]
                end
        "#
        ));
    }

    #[test]
    fn test_userdata() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type any
            local value
            local tp = type(value)

            if tp == 'userdata' then
                ---@cast value userdata
                if value['type'] then
                end
            end
        "#
        ));
    }

    #[test]
    fn test_has_nil() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"

                ---@type table<string, boolean>
                local includedNameMap = {}

                ---@param name? string
                local function a(name)
                    if not includedNameMap[name] then
                    end
                end
        "#
        ));
    }

    #[test]
    fn test_super_integer() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type table<integer, string>
            local t = {}

            ---@class NewKey: integer

            ---@type NewKey
            local key = 1

            local a = t[key]

        "#
        ));
    }

    #[test]
    fn test_generic_super() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic Super: string
            ---@param super? `Super`
            local function declare(super)
                ---@type table<string, string>
                local config

                local superClass = config[super]
            end
        "#
        ));
    }

    #[test]
    fn test_generic_constraint_unknown_field() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@class Animal
            ---@field name string
            ---@field age integer

            ---@generic T: Animal
            ---@param animal T
            ---@return T
            function checkAnimal(animal)
                local a = animal.name
            end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@class Animal
            ---@field name string
            ---@field age integer

            ---@generic T: Animal
            ---@param animal T
            ---@return T
            function checkAnimal(animal)
                local a = animal.test
            end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic T
            ---@param value T
            local function checkValue(value)
                local a = value.test
            end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic K: string
            ---@param key K
            local function readStringKey(key)
                ---@type table<string, string>
                local values
                local value = values[key]
            end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic K: string
            ---@param key K
            local function readIntegerKey(key)
                ---@type table<integer, string>
                local values
                local value = values[key]
            end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic K
            ---@param key K
            local function readUnknownKey(key)
                ---@type table<integer, string>
                local values
                local value = values[key]
            end
        "#
        ));
    }

    #[test]
    fn test_ref_field() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum ReactiveFlags
                local ReactiveFlags = {
                    IS_REF = { '<IS_REF>' },
                }
                local IS_REF = ReactiveFlags.IS_REF

                ---@class ObjectRefImpl
                local ObjectRefImpl = {}

                function ObjectRefImpl.new()
                    ---@class (constructor) ObjectRefImpl
                    local self = {
                        [IS_REF] = true, -- 标记为ref
                    }
                end

                ---@param a ObjectRefImpl
                local function name(a)
                    local c = a[IS_REF]
                end
        "#
        ));
    }

    #[test]
    fn test_string_add_enum_key() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class py.GameAPI
                GameAPI = {}

                function GameAPI.get_kv_pair_value_unit_entity(handle, key) end

                function GameAPI.get_kv_pair_value_unit_name() end

                ---@enum(key) KV.SupportTypeEnum
                local apiAlias = {
                    Unit         = 'unit_entity',
                    UnitKey      = 'unit_name',
                }

                ---@param lua_type 'boolean' | 'number' | 'integer' | 'string' | 'table' | KV.SupportTypeEnum
                ---@return any
                local function kv_load_from_handle(lua_type)
                    local alias = apiAlias[lua_type]
                    local api = GameAPI['get_kv_pair_value_' .. alias]
                end
        "#
        ));
    }

    #[test]
    fn test_global_arg_override() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let mut emmyrc = ws.analysis.emmyrc.deref().clone();
        emmyrc.strict.meta_override_file_define = false;
        ws.analysis.update_config(Arc::new(emmyrc));

        ws.def(
            r#"
        ---@class py.Dict

        ---@return py.Dict
        local function lua_get_start_args() end

        ---@type table<string, string>
        arg = lua_get_start_args()
        "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local function isDebuggerValid()
                if arg['lua_multi_mode'] == 'true' then
                end
            end
        "#
        ));
    }

    #[test]
    fn test_if_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type table<int, string>
            local arg = {}
            if arg['test'] == 'true' then
            end
        "#
        ));
    }

    #[test]
    fn test_enum_field_1() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                ---@enum Enum
                local Enum = {
                    a = 1,
                }
        "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@param p Enum
                function func(p)
                    local x1 = p.a
                end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@param p Enum
                function func(p)
                    local x1 = p
                    local x2 = x1.a
                end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@param p Enum
                function func(p)
                    local x1 = p
                    local x2 = x1
                    local x3 = x2.a
                end
        "#
        ));
    }

    #[test]
    fn test_if_custom_type_1() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                ---@enum Flags
                Flags = {
                    b = 1
                }
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"

                if Flags.a then
                end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"

                if Flags['a'] then
                end
        "#
        ));
    }

    #[test]
    fn test_if_custom_type_2() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                ---@class Flags
                ---@field a number
                Flags = {}
            "#,
        );

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                if Flags.b then
                end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                if Flags["b"] then
                end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@type string
                local a
                if Flags[a] then
                end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@type string
                local c
                if Flags[c] then
                end
        "#
        ));
    }

    #[test]
    fn test_export() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            r#"
            local export = {}

            return export
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local a = require("a")
            a.func()
            "#,
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local a = require("a").ABC
            "#,
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local export = {}

            export.aaa()

            return export

            "#,
        ));
    }

    #[test]
    fn test_keyof_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
        ---@class SuiteHooks
        ---@field beforeAll string

        ---@type SuiteHooks
        hooks = {}

        ---@type keyof SuiteHooks
        name = "beforeAll"
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        local a = hooks[name]
        "#
        ));
    }

    #[test]
    fn test_issue_1018() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@alias TypeGuard<T> boolean

            ---@class MyClass
            ---@class MyInheritedClass : MyClass
            ---@field test fun(): void

            ---@param instance MyClass
            ---@return TypeGuard<MyInheritedClass>
            function typeguard(instance)
                return true
            end


            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type MyClass
            local instance = {}
            if typeguard(instance) then
                instance:test()
            end
        "#
        ));
    }

    #[test]
    fn test_intersection_array_index_access() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        // Accessing [1] on an intersection type containing an array should not report undefined-field
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            function test(...)
                local values = table.pack(...)
                local e = values[1]
            end
            "#
        ));

        // Explicit intersection type annotation
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type integer[] & { n: integer }
            local values
            local e = values[1]
            "#
        ));
    }

    #[test]
    fn test_array_index_with_integer_literal_union() {
        let mut ws = VirtualWorkspace::new();
        let code = r#"
            ---@alias IntegerPartIndex
            ---| 1
            ---| 2

            ---@alias NumericPartIndex
            ---| 1
            ---| number

            local parts --- @type string[]
            local id --- @type 1|2
            local alias_id --- @type IntegerPartIndex
            local numeric_id --- @type NumericPartIndex
            result = parts[id]
            alias_result = parts[alias_id]
            numeric_result = parts[numeric_id]
            "#;

        assert!(ws.has_no_diagnostic(DiagnosticCode::UndefinedField, code));
        assert_eq!(ws.expr_ty("result"), ws.ty("string?"));
        assert_eq!(ws.expr_ty("alias_result"), ws.ty("string?"));
        assert_eq!(ws.expr_ty("numeric_result"), ws.ty("string?"));
    }

    #[test]
    fn test_table_generic_value_with_thread_key() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Box<T>
                ---@field value T

                ---@class Container
                ---@field items table<thread, Box<unknown>?>
                local Container = {}

                ---@param co thread
                function Container:get(co)
                    local item = self.items[co]
                    return item
                end
            "#
        ));
    }

    #[test]
    fn test_table_generic_value_with_boolean_key() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Box<T>
                ---@field value T

                ---@class Container
                ---@field items table<boolean, Box<unknown>?>
                local Container = {}

                ---@param key boolean
                function Container:get(key)
                    local item = self.items[key]
                    return item
                end
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_class_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Foo
                ---@field x number

                ---@alias FooAlias Foo

                ---@type FooAlias
                local foo
                local _ = foo.x
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_object_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias ObjAlias { x: number }

                ---@type ObjAlias
                local foo
                local _ = foo.x
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_reports_missing() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Foo
                ---@field x number

                ---@alias FooAlias Foo

                ---@type FooAlias
                local foo
                local _ = foo.missing
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_unknown_any() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias Anything unknown

                ---@type Anything
                local a
                local _ = a.foo
            "#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias Anything any

                ---@type Anything
                local a
                local _ = a.foo
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_generic_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Box
                ---@field value string

                ---@alias GenericBox<T> Box

                ---@type GenericBox<number>
                local box
                local _ = box.value
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_cross_file() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "types.lua",
            "---@class Foo
---@field x number
---@alias FooAlias Foo",
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@type FooAlias
                local foo
                local _ = foo.x
            "#
        ));
    }

    #[test]
    fn test_global_runtime_class_members_cross_file() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "player_api.lua",
            "---@meta
---@class _KLuaPlayer
_KLuaPlayer = {}
---@param szMsg string
function _KLuaPlayer.Msg(szMsg) end",
        );
        ws.def_file("alias.lua", "---@alias KLuaPlayer _KLuaPlayer");
        ws.def_file(
            "kplayer.lua",
            "---@class KPlayer
KPlayer = {}
---@return KLuaPlayer
function KPlayer.GetPlayerObjById() end",
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                local pPlayer = KPlayer.GetPlayerObjById()
                pPlayer.Msg("hello")
            "#
        ));
    }
    #[test]
    fn string_alias_keys_match_dictionary_and_class_indices() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@alias Identifier string
            ---@alias ChainedIdentifier Identifier
            ---@alias OptionalIdentifier ChainedIdentifier|nil
            ---@alias LiteralIdentifier 'item'|'fluid'
            ---@class StringDictionary
            ---@field [string] number
        "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@param key ChainedIdentifier
            ---@param optional OptionalIdentifier
            ---@param literal LiteralIdentifier
            ---@param mixed ChainedIdentifier|integer
            ---@param map table<string, number>
            ---@param object StringDictionary
            local function update(key, optional, literal, mixed, map, object)
                map[key] = (map[key] or 0) + 1
                object[key] = map[literal]
                if optional then map[optional] = object[literal] end
                map[mixed] = 0
            end
        "#
        ));
    }

    #[test]
    fn string_alias_keys_keep_rejecting_incompatible_keys() {
        let mut ws = VirtualWorkspace::new();
        let source = r#"
            ---@alias NumericKey integer
            ---@class StringDictionary
            ---@field [string] number
            ---@param key NumericKey
            ---@param map table<string, number>
            ---@param object StringDictionary
            local function update(key, map, object)
                map[key] = 1
                object[key] = 2
            end
        "#;
        let diagnostics = crate::check::test::check_source(source);
        let fields = diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::UndefinedField)
            .collect::<Vec<_>>();
        assert_eq!(fields.len(), 2, "{diagnostics:#?}");
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@alias Identifier string
            ---@param key Identifier
            ---@param map table<integer, number>
            local function update(key, map) map[key] = 1 end
        "#
        ));
    }

    #[test]
    fn string_alias_keys_handle_cycles() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@alias CycleA CycleB
            ---@alias CycleB CycleA
            ---@param key CycleA
            ---@param map table<string, number>
            local function update(key, map) map[key] = 1 end
        "#
        ));
    }
}

#[googletest::gtest]
fn enum_runtime_cross_file_global_members() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "constants.lua",
        r#"
        ---@enum transport.DistanceResult
        DISTANCE_RESULT = { AVAILABLE = 0, UNREACHABLE = -2 }
    "#,
    );
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        local a = DISTANCE_RESULT.UNREACHABLE
        local b = DISTANCE_RESULT['AVAILABLE']
        return a, b
    "#
        ),
        eq(true)
    );
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            "return DISTANCE_RESULT.TYPO"
        ),
        eq(false)
    );
}

#[googletest::gtest]
fn enum_runtime_cross_file_values_are_not_runtime_tables() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "constants.lua",
        r#"
        ---@enum transport.DistanceResult
        DISTANCE_RESULT = { AVAILABLE = 0, UNREACHABLE = -2 }
        ---@type transport.DistanceResult
        CURRENT_DISTANCE = DISTANCE_RESULT.AVAILABLE
    "#,
    );
    for source in [
        "return CURRENT_DISTANCE.UNREACHABLE",
        "---@param result transport.DistanceResult\nlocal function f(result) return result.UNREACHABLE end",
        "---@type transport.DistanceResult\nlocal DISTANCE_RESULT = 0\nreturn DISTANCE_RESULT.UNREACHABLE",
    ] {
        assert_that!(
            ws.has_no_diagnostic(DiagnosticCode::UndefinedField, source),
            eq(false),
            "{source}"
        );
    }
}

#[googletest::gtest]
fn enum_runtime_same_file_local_members() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    for name in ["LocalEnum", "Alias"] {
        let mut ws = VirtualWorkspace::new();
        let declaration =
            format!("---@enum LocalEnum\nlocal {name} = {{READY = 1, STOPPED = -2}}\n");
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::UndefinedField,
                &format!(
                    "{declaration} local a = {name}.READY\nif {name}['STOPPED'] then return a end"
                )
            ),
            eq(true),
            "{name}"
        );
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::UndefinedField,
                &format!("{declaration} if {name}['TYPO'] then return end")
            ),
            eq(false),
            "{name}"
        );
    }
}

#[googletest::gtest]
fn array_append_after_unrelated_declarations() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let sources = [
        // No declaration at all: the baseline must stay clean.
        r#"
        local info = {}
        info[#info + 1] = ''
    "#,
        // A class declared earlier must not leak onto later table literals.
        r#"
        ---@class SomeClass
        ---@field name string
        local SomeClass = {}
        local function new() return SomeClass end

        local info = {}
        info[#info + 1] = ''
    "#,
        // An alias declared earlier must not leak either.
        r#"
        ---@alias NameList string[]
        local function names() return {} end

        local info = {}
        info[#info + 1] = ''
    "#,
        // The reported real-world shape: alias declared right above an unrelated table.
        r#"
        ---@alias Hint string
        local Hints = {}

        local info = {}
        info[#info + 1] = ''
        local _ = info[#info]
    "#,
    ];
    for source in sources {
        let mut ws = VirtualWorkspace::new();
        assert_that!(
            ws.has_no_diagnostic(DiagnosticCode::UndefinedField, source),
            eq(true),
            "{source}"
        );
    }
}

#[googletest::gtest]
fn class_binds_by_doc_comment_ownership_not_name() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        ---@class Item
        ---@field a number
        local unit = {}
        local _ = unit.typo
    "#
        ),
        eq(false)
    );
    let mut ws = VirtualWorkspace::new();
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        ---@class Item
        ---@field a number
        local unit = {}
        local _ = unit.a
    "#
        ),
        eq(true)
    );
}

#[googletest::gtest]
fn enum_runtime_cross_file_dynamic_and_conditional_keys() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    ws.def_file("constants.lua", "---@enum Status\nSTATUS = { READY = 1 }");
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        ---@param key string
        local function get(key) return STATUS[key] end
        if STATUS['READY'] then return get('READY') end
    "#
        ),
        eq(true)
    );
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            "if STATUS['TYPO'] then return end"
        ),
        eq(false)
    );
}

#[test]
fn test_dynamic_string_alias_member_keys() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    let mut ws = VirtualWorkspace::new();
    assert!(ws.has_no_diagnostic(
        DiagnosticCode::UndefinedField,
        r#"
        ---@class PrototypeMap
        ---@field item string
        ---@field fluid string
        ---@alias Kind "item"|"fluid"
        ---@alias KindAlias Kind
        ---@class Signal
        ---@field type KindAlias
        ---@param prototypes PrototypeMap
        ---@param signal Signal
        local function lookup(prototypes, signal)
            local direct = prototypes[signal.type]
            return direct
        end
    "#
    ));
}

#[test]
fn test_dynamic_string_alias_key_negative_cases() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for key in ["false", "1"] {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            &format!(
                r#"
            ---@class PrototypeMap
            ---@field item string
            ---@alias Key {key}
            ---@param prototypes PrototypeMap
            ---@param key Key
            local function lookup(prototypes, key) return prototypes[key] end
        "#
            )
        ));
    }
}

#[test]
fn test_recursive_dynamic_string_alias_keys_terminate() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    let mut ws = VirtualWorkspace::new();
    assert!(!ws.has_no_diagnostic(
        DiagnosticCode::UndefinedField,
        r#"
        ---@class Map
        ---@field item string
        ---@alias A B|false
        ---@alias B A|1
        ---@param map Map
        ---@param key A
        local function lookup(map, key) return map[key] end
    "#
    ));
}

#[test]
fn string_alias_keys_follow_long_cross_file_chains() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    let mut ws = VirtualWorkspace::new();
    let mut definitions = String::from("---@alias Key0 string\n");
    for n in 1..80 {
        definitions.push_str(&format!("---@alias Key{n} Key{}\n", n - 1));
    }
    ws.def_file("keys.lua", &definitions);
    assert!(ws.has_no_diagnostic(
        DiagnosticCode::UndefinedField,
        "---@type table<string,integer>\nlocal values\n---@type Key79\nlocal key\nvalues[key] = 1"
    ));
}

#[cfg(test)]
mod numeric_enum_indices {
    use crate::{DiagnosticCode, VirtualWorkspace};
    #[test]
    fn numeric_enum_index_accepts_array_dictionary_and_class_keys() {
        for owner in ["integer[]", "table<integer, integer>", "NumericIndex"] {
            let mut ws = VirtualWorkspace::new();
            assert!(
                ws.has_no_diagnostic(
                    DiagnosticCode::UndefinedField,
                    &format!(
                        r#"
                ---@enum Limit
                local Limit = {{ all = 1, ten = 2, twentyfive = 3 }}
                ---@alias LimitAlias Limit

                ---@class State
                ---@field limit LimitAlias

                ---@class NumericIndex
                ---@field [integer] integer

                ---@param values {owner}
                ---@param state State?
                local function read(values, state)
                    ---@cast state -?
                    return values[state.limit]
                end
            "#
                    )
                ),
                "owner: {owner}"
            );
        }
    }

    #[test]
    fn numeric_enum_index_rejects_nonnumeric_values() {
        for values in ["name = 'name'", "one = 1, name = 'name'", "flag = true"] {
            let mut ws = VirtualWorkspace::new();
            assert!(
                !ws.has_no_diagnostic(
                    DiagnosticCode::UndefinedField,
                    &format!(
                        r#"
                ---@enum InvalidIndex
                local InvalidIndex = {{ {values} }}
                ---@param values integer[]
                ---@param key InvalidIndex
                local function read(values, key)
                    return values[key]
                end
            "#
                    )
                ),
                "enum: {values}"
            );
        }
    }
}

#[test]
fn numeric_dictionary_keys_resolve_aliases_in_unions() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for domain in ["integer", "number", "EntityId"] {
        for (key, valid) in [
            ("EntityId?", true),
            ("Label|EntityId", true),
            ("EntityId|Label", true),
            ("DocumentedKey", true),
            ("RecursiveKey", true),
            ("Label?", false),
        ] {
            let mut ws = VirtualWorkspace::new();
            let source = format!(
                "---@alias EntityId integer\n---@alias Label string\n---@alias DocumentedKey\n---| Label\n---| EntityId\n---@alias RecursiveKey RecursiveKey|EntityId\n---@param map table<{domain},string>\n---@param key {key}\nlocal function read(map, key) return map[key] end"
            );
            assert_eq!(
                ws.has_no_diagnostic(DiagnosticCode::UndefinedField, &source),
                valid,
                "{domain}: {key}"
            );
        }
    }
}

#[test]
fn primitive_key_aliases_preserve_the_declared_domain() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    for (domain, key, valid) in [
        ("string", "string?", true),
        ("string", "NestedKey", true),
        ("string", "integer", false),
        ("number", "number?", true),
        ("\n---| number", "number", true),
        ("\n---| number", "string", false),
        ("1", "1", true),
        ("1", "2", false),
    ] {
        let mut ws = VirtualWorkspace::new();
        let mut config = ws.get_emmyrc();
        config.strict.doc_base_const_match_base_type = false;
        ws.update_emmyrc(config);
        let source = format!(
            "---@alias Domain {domain}\n---@alias NestedKey Domain\n---@param map table<Domain,string>\n---@param key {key}\nlocal function read(map, key) return map[key] end"
        );
        assert_eq!(
            ws.has_no_diagnostic(DiagnosticCode::UndefinedField, &source),
            valid,
            "{domain}: {key}"
        );
    }
}
