#[cfg(test)]
mod test {
    use hashbrown::HashSet;

    use crate::{LuaType, VirtualWorkspace};

    #[test]
    fn test_closure_param_infer() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        ---@alias foo (fun(tbl: any): (number, string))

        ---@type foo
        local b = {}

        for k3, v3 in b do
            k1 = k3
            v1 = v3
        end


        ---@class bar
        ---@overload fun(tbl: any): (number, string)

        ---@type bar
        local c = {}

        for k4, v4 in c do
            k2 = k4
            v2 = v4
        end
        "#,
        );

        assert_eq!(ws.expr_ty("k1"), LuaType::Number);
        assert_eq!(ws.expr_ty("v1"), LuaType::String);
        assert_eq!(ws.expr_ty("k2"), LuaType::Number);
        assert_eq!(ws.expr_ty("v2"), LuaType::String);
    }

    #[test]
    fn test_issue_227() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
        local a --- @type any

        for k in pairs(a) do
            -- k should be any not integer
            d = k
        end
        "#,
        );

        assert_eq!(ws.expr_ty("d"), LuaType::Any);
    }

    #[test]
    fn test_issue_321() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
        ---@return fun():string?
        local function test(...) end

        for k in test() do
            -- k can't be nil
            d = k
        end
        "#,
        );

        assert_eq!(ws.expr_ty("d"), LuaType::String);
    }

    #[test]
    fn test_issue_490() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        ---@generic T: table, K, V
        ---@param t T
        ---@return fun(table: table<K, V>, index?: K):K, V
        ---@return T
        local function spairs(t) end

        --- @type table<string, integer>
        local t = { a = 1, b = 2, c = 3 }
        for name, value in spairs(t) do
            a = name
            b = value
        end
        "#,
        );

        let a = ws.expr_ty("a");
        let b = ws.expr_ty("b");
        assert_eq!(a, LuaType::String);
        assert_eq!(b, LuaType::Integer);
    }

    #[test]
    fn test_enum_key_pairs() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            --- @enum Severity
            local severity = {
                ERROR = 1,
                WARN = 2,
                INFO = 3,
                HINT = 4,
            }

            local severities = {
                [severity.ERROR] = 1,
                [severity.WARN] = 2,
                [severity.INFO] = 3,
                [severity.HINT] = 4,
            }

            for k in pairs(severities) do
                key = k
            end
        "#,
        );

        let key_ty = ws.expr_ty("key");
        let LuaType::Union(union) = key_ty else {
            panic!("expected enum key union, got {:?}", key_ty);
        };
        let set = union.into_set();
        let expected: HashSet<_> = vec![
            LuaType::IntegerConst(1),
            LuaType::IntegerConst(2),
            LuaType::IntegerConst(3),
            LuaType::IntegerConst(4),
        ]
        .into_iter()
        .collect();
        assert_eq!(set, expected);
    }

    #[test]
    fn pairs_named_record_fields() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "records.lua",
            r#"
            ---@class Names
            ---@field base string[]
            ---@field advanced? string[]

            ---@class (exact) ExactNames
            ---@field base string[]
            ---@field advanced string[]
        "#,
        );
        ws.def(
            r#"
            ---@param names Names
            ---@param exact ExactNames
            local function visit(names, exact)
                for k, rows in pairs(names) do
                    open_key = k
                    open_rows = rows
                    for _, name in pairs(rows) do inner = name end
                end
                for k, rows in pairs(exact) do
                    exact_key = k
                    exact_rows = rows
                end
            end
        "#,
        );
        assert_eq!(ws.expr_ty("open_key"), LuaType::String);
        {
            let key = ws.expr_ty("exact_key");
            let LuaType::Union(keys) = key else {
                panic!("{key:?}")
            };
            assert_eq!(
                keys.into_set(),
                HashSet::from([
                    LuaType::StringConst(smol_str::SmolStr::new("base").into()),
                    LuaType::StringConst(smol_str::SmolStr::new("advanced").into())
                ])
            );
        }
        for name in ["open_rows", "exact_rows"] {
            assert_eq!(ws.expr_ty(name), ws.ty("string[]"), "{name}");
        }
        assert_eq!(ws.expr_ty("inner"), LuaType::String);
    }

    #[test]
    fn pairs_named_record_inheritance_and_mixed_keys() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class Parent
            ---@field count integer
            local Parent = {}
            function Parent:reset() end

            ---@class Child: Parent
            ---@field [1] string
            ---@param child Child
            local function visit(child)
                for k, v in pairs(child) do
                    mixed_key = k
                    mixed_value = v
                end
                for _, v in ipairs(child) do only_numeric = v end
            end
        "#,
        );
        assert_eq!(ws.expr_ty("mixed_key"), ws.ty("string|integer"));
        assert_eq!(ws.expr_ty("mixed_value"), ws.ty("integer|string"));
        assert_eq!(ws.expr_ty("only_numeric"), LuaType::String);
    }

    #[test]
    fn pairs_named_record_runtime_tables() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class M
            ---@field version string
            local M = {}
            function M.run() end
            for k, v in pairs(M) do class_key = k; class_value = v end
            local alias = M
            local ns = {M=M}
            for _, v in pairs(alias) do alias_value = v end
            for _, v in pairs((M)) do paren_value = v end
            for _, v in pairs(ns.M) do member_value = v end

            ---@param c M
            local function visit(c)
                for _, v in pairs(c) do parameter_value = v end
            end
        "#,
        );
        // The shared runtime class type cannot distinguish aliases from instances.
        assert_eq!(ws.expr_ty("class_key"), LuaType::Unknown);
        for name in [
            "class_value",
            "alias_value",
            "paren_value",
            "member_value",
            "parameter_value",
        ] {
            assert_eq!(ws.expr_ty(name), LuaType::Unknown, "{name}");
        }
    }

    #[test]
    fn pairs_named_record_nullable_values_and_partial_parent() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "parent.lua",
            "---@class (partial) Parent\n---@field other integer",
        );
        ws.def_file(
            "records.lua",
            r#"
            ---@class (partial) Parent
            ---@field first string
            ---@class Child: Parent
            ---@field ok boolean
            ---@class Explicit
            ---@field x string|nil
            ---@class (exact) Optional
            ---@field x? integer
        "#,
        );
        ws.def(
            r#"
            ---@class (exact) Methods
            ---@field version string
            local M = {}
            function M.run() end
            ---@param c Child
            ---@param r Explicit
            ---@param e Optional
            local function run(c, r, e)
                for _, v in pairs(c) do child_value = v end
                for _, v in pairs(r) do explicit_value = v end
                for _, v in pairs(e) do optional_value = v end
                for _, v in pairs(M) do method_value = v end
            end
        "#,
        );
        assert_eq!(ws.expr_ty("child_value"), ws.ty("boolean|string|integer"));
        assert_eq!(ws.expr_ty("explicit_value"), LuaType::String);
        assert_eq!(ws.expr_ty("optional_value"), LuaType::Integer);
        assert_eq!(ws.expr_ty("method_value"), LuaType::Unknown);
    }

    #[test]
    fn pairs_named_record_shared_class_comment() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class Options
            ---@field name string
            ---@class Module
            local Module = {}
            function Module.run() end
            ---@param opts Options
            local function visit(opts)
                for _, value in pairs(opts) do shared_value = value end
            end
        "#,
        );
        // Both annotations share the owner. The runtime table itself can be
        // typed as Options, so it is unsafe to assume all values are strings.
        assert_eq!(ws.expr_ty("shared_value"), LuaType::Unknown);
    }

    #[test]
    fn pairs_named_record_plain_table_base_and_alias() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class Label: table
            ---@field text string
            ---@alias LabelAlias Label

            ---@param label Label
            ---@param alias LabelAlias
            local function visit(label, alias)
                for _, v in pairs(label) do direct_label = v end
                for _, v in pairs(alias) do alias_label = v end
            end
        "#,
        );
        assert_eq!(ws.expr_ty("direct_label"), LuaType::String);
        assert_eq!(ws.expr_ty("alias_label"), LuaType::String);
    }

    #[test]
    fn pairs_named_record_positional_bases_and_optional_parameter() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class List: string[]
            ---@field n integer
            ---@class TupleBase: [string, string]
            ---@class TupleChild: TupleBase
            ---@field n integer
            ---@class Options
            ---@field name string

            ---@param list List
            ---@param tuple TupleChild
            ---@param opts Options?
            local function visit(list, tuple, opts)
                for _, v in pairs(list) do list_value = v end
                for _, v in pairs(tuple) do tuple_value = v end
                for _, v in pairs(opts) do before_guard = v end
                if opts then
                    for _, v in pairs(opts) do after_guard = v end
                end
            end
        "#,
        );
        assert_eq!(ws.expr_ty("list_value"), LuaType::String);
        assert_eq!(ws.expr_ty("tuple_value"), LuaType::Unknown);
        // An optional argument is not a record until narrowed.
        assert_eq!(ws.expr_ty("before_guard"), LuaType::Unknown);
        assert_eq!(ws.expr_ty("after_guard"), LuaType::String);
    }

    #[test]
    fn pairs_named_record_iterator_precedence() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class Box<T>
            ---@field value T
            ---@class PlainDict: table<string, number>
            ---@class Dict: table<string, number>
            ---@field count integer
            ---@class Indexed
            ---@field count integer
            ---@field [string] string
            ---@class Hook
            ---@field base boolean
            ---@field __pairs fun(): fun(): string, integer

            ---@param b Box<string>
            ---@param d Dict
            ---@param i Indexed
            ---@param h Hook
            ---@param plain PlainDict
            local function visit(b, d, i, h, plain)
                for _, v in pairs(plain) do plain_value = v end
                for k, v in pairs(b) do
                    generic_value = v
                    if k == "extra" then extra_key = k end
                end
                for _, v in pairs(d) do dict_value = v end
                for _, v in pairs(i) do index_value = v end
                for _, v in pairs(h) do hook_value = v end
                local function pairs(_) return function() return 1, true end end
                for _, v in pairs(b) do shadow_value = v end
            end
        "#,
        );
        assert_eq!(ws.expr_ty("generic_value"), LuaType::String);
        assert_eq!(ws.expr_ty("extra_key"), ws.ty("'extra'"));
        // Adding a field must preserve the inherited dictionary iterator.
        assert_eq!(ws.expr_ty("dict_value"), ws.expr_ty("plain_value"));
        // TODO: The existing string-index iterator cannot yet resolve this value.
        assert_eq!(ws.expr_ty("index_value"), LuaType::Unknown);
        assert_eq!(ws.expr_ty("hook_value"), LuaType::Integer);
        // This local iterator already yields unknown. It must not pick up Box's fields.
        assert_eq!(ws.expr_ty("shadow_value"), LuaType::Unknown);
    }

    #[test]
    fn pairs_named_record_cross_file_and_numeric_controls() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file("plain.lua", "return {run = function() end}");
        ws.def_file(
            "returned.lua",
            "---@class Returned\n---@field version string\nreturn {run = function() end}",
        );
        ws.def_file("api.lua", "---@class Api\n---@field version string\nlocal Api = {}\nfunction Api.run() end\nreturn Api");
        ws.def_file(
            "types.lua",
            r#"
            ---@class Numeric
            ---@field [1] string
            ---@class BaseRecord
            ---@field inherited string
            ---@class (exact) ExactChild: BaseRecord
            ---@field own integer
        "#,
        );
        ws.def(
            r#"
            for _, v in pairs(require("api")) do api_value = v end
            for _, v in pairs(require("plain")) do plain_function = v end
            for _, v in pairs(require("returned")) do returned_value = v end
            ---@param a Numeric
            ---@param b ExactChild
            local function visit(a, b)
                for _, v in pairs(a) do numeric_value = v end
                for k, v in pairs(b) do inherited_key = k; inherited_value = v end
            end
        "#,
        );
        assert_eq!(ws.expr_ty("api_value"), LuaType::Unknown);
        // Other inference changes can resolve a literal function field.
        // Attaching a class must preserve the undecorated iterator result.
        assert_eq!(ws.expr_ty("returned_value"), ws.expr_ty("plain_function"));
        assert!(matches!(
            ws.expr_ty("returned_value"),
            LuaType::Unknown | LuaType::Function
        ));
        assert_eq!(ws.expr_ty("numeric_value"), LuaType::String);
        assert_eq!(ws.expr_ty("inherited_key"), ws.ty("'inherited'|'own'"));
        assert_eq!(ws.expr_ty("inherited_value"), ws.ty("integer|string"));
    }

    #[test]
    fn pairs_named_record_ambiguous_owners_and_exact_mixed_keys() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "first.lua",
            "---@class (partial) Parts\n---@field first string",
        );
        ws.def_file(
            "second.lua",
            "---@class (partial) Parts\n---@field second string",
        );
        ws.def_file(
            "mixed.lua",
            "---@class (exact) Mixed\n---@field item string\n---@field [1] number",
        );
        ws.def(
            r#"
            local ns = {
                ---@class Methods
                ---@field version string
                M = {},
            }
            function ns.M.run() end
            for _, v in pairs(ns.M) do owner_value = v end
            ---@param parts Parts
            ---@param mixed Mixed
            local function visit(parts, mixed)
                for _, v in pairs(parts) do parts_value = v end
                for k, v in pairs(mixed) do mixed_k = k; mixed_v = v end
            end
        "#,
        );
        assert_eq!(ws.expr_ty("owner_value"), LuaType::Unknown);
        // Multiple declarations deliberately use the standard iterator.
        assert_eq!(ws.expr_ty("parts_value"), LuaType::Unknown);
        assert_eq!(ws.expr_ty("mixed_k"), ws.ty("'item'|1"));
        assert_eq!(ws.expr_ty("mixed_v"), ws.ty("string|number"));
    }

    #[test]
    fn test_pairs_expr_key_type() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            local key = tostring(1)
            local t = {
                [key] = 1,
            }

            for k in pairs(t) do
                key_out = k
            end
        "#,
        );

        assert_eq!(ws.expr_ty("key_out"), LuaType::String);
    }

    #[test]
    fn test_pairs_value_field_integer_keys() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            local t = { 10, 20, 30 }

            for k, v in pairs(t) do
                key_out = k
                value_out = v
            end
        "#,
        );

        let key_out = ws.expr_ty("key_out");
        let value_out = ws.expr_ty("value_out");
        let LuaType::Union(key_union) = key_out else {
            panic!("expected integer key union, got {:?}", key_out);
        };
        let LuaType::Union(value_union) = value_out else {
            panic!("expected value union, got {:?}", value_out);
        };

        let expected_keys: HashSet<_> = vec![
            LuaType::IntegerConst(1),
            LuaType::IntegerConst(2),
            LuaType::IntegerConst(3),
        ]
        .into_iter()
        .collect();
        let expected_values: HashSet<_> = vec![
            LuaType::DocIntegerConst(10),
            LuaType::DocIntegerConst(20),
            LuaType::DocIntegerConst(30),
        ]
        .into_iter()
        .collect();

        assert_eq!(key_union.into_set(), expected_keys);
        assert_eq!(value_union.into_set(), expected_values);
    }

    #[test]
    fn test_pairs_self_iterator_method_does_not_recurse() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@class Base
            local base = {}
            function base:iter()
                return pairs(self)
            end

            ---@generic T
            ---@param e T
            ---@return T | Base
            function Enum(e)
            end

            local Event = Enum {
                A = 1,
                B = 2,
            }

            for k, v in Event:iter() do
                key_out = k
                value_out = v
            end
        "#,
        );

        let _ = ws.expr_ty("key_out");
        let _ = ws.expr_ty("value_out");
    }

    #[test]
    fn test_issue_291() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            --- @class A
            --- @field [integer] string
            --- @field a boolean
            --- @field b number
            local a

            for _, v in ipairs(a) do
                d = v
            end
        "#,
        );

        assert_eq!(ws.expr_ty("d"), LuaType::String);
    }

    #[test]
    fn test_issue_291_2() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            --- @class A
            --- @field [1] string
            --- @field [2] number
            local a

            for _, v in ipairs(a) do
                d = v
            end
        "#,
        );

        assert_eq!(
            ws.expr_ty("d"),
            LuaType::union(vec![LuaType::String, LuaType::Number]),
        );
    }
}
