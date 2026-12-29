#[cfg(test)]
mod test {
    use hashbrown::HashSet;

    use crate::{LuaType, VirtualWorkspace};

    #[test]
    fn pairs_enum_table_imported_field() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "constants.lua",
            r#"
            local constants = {}
            constants.defines = {
                ---@enum Test.Mode
                modes = { pass = 1, invert = 2, drop = 3 },
            }
            return constants
            "#,
        );
        ws.def(
            r#"
            local constants = require("constants")
            for k, v in pairs(constants.defines.modes) do
                mode_name = k
                mode_value = v
            end
            local modes = require("constants").defines.modes
            for k, v in pairs(modes) do
                alias_name = k
                alias_value = v
            end
            "#,
        );
        assert_eq!(ws.expr_ty("alias_name"), ws.expr_ty("mode_name"));
        assert_eq!(ws.expr_ty("alias_value"), ws.expr_ty("mode_value"));
        let LuaType::Union(names) = ws.expr_ty("mode_name") else {
            panic!("expected the three enum names");
        };
        assert_eq!(
            names.into_set(),
            ["pass", "invert", "drop"]
                .map(|name| LuaType::StringConst(smol_str::SmolStr::new(name).into()))
                .into_iter()
                .collect()
        );
        assert_eq!(
            ws.expr_ty("mode_value"),
            LuaType::union(vec![
                LuaType::DocIntegerConst(1),
                LuaType::DocIntegerConst(2),
                LuaType::DocIntegerConst(3)
            ])
        );
    }

    #[test]
    fn pairs_enum_table_distinguishes_values_from_the_table() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@enum Color
            local colors = { red = "R", blue = "B" }
            local alias = colors
            local second = alias
            for k, v in pairs((second)) do
                color_name = k
                color_code = v
            end

            ---@param color Color
            local function visit(color)
                for k, v in pairs(color) do
                    scalar_key = k
                    scalar_value = v
                end
            end
            "#,
        );
        assert_eq!(ws.expr_ty("color_name"), ws.ty("'red' | 'blue'"));
        assert_eq!(
            ws.expr_ty("color_code"),
            LuaType::union(vec![
                LuaType::DocStringConst(smol_str::SmolStr::new("R").into()),
                LuaType::DocStringConst(smol_str::SmolStr::new("B").into())
            ])
        );
        assert_eq!(ws.expr_ty("scalar_key"), LuaType::Unknown);
        assert_eq!(ws.expr_ty("scalar_value"), LuaType::Unknown);
    }

    #[test]
    fn pairs_enum_table_numeric_keys() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@enum Label
            local labels = { [1] = "a", [2] = "b" }
            for k, v in pairs(labels) do number = k; label = v end
        "#,
        );
        assert_eq!(
            ws.expr_ty("number"),
            LuaType::union(vec![LuaType::IntegerConst(1), LuaType::IntegerConst(2)])
        );
        assert_eq!(
            ws.expr_ty("label"),
            LuaType::union(vec![
                LuaType::DocStringConst(smol_str::SmolStr::new("a").into()),
                LuaType::DocStringConst(smol_str::SmolStr::new("b").into()),
            ])
        );
    }

    #[test]
    fn pairs_enum_table_key_enum_uses_stored_values() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@enum (key) Toggle
            local toggles = { on = 1, off = 0 }
            for k, v in pairs(toggles) do
                toggle_name = k
                toggle_value = v
            end
            "#,
        );
        assert_eq!(ws.expr_ty("toggle_name"), ws.ty("'on' | 'off'"));
        assert_eq!(
            ws.expr_ty("toggle_value"),
            LuaType::union(vec![
                LuaType::DocIntegerConst(1),
                LuaType::DocIntegerConst(0)
            ])
        );
    }

    #[test]
    fn pairs_enum_table_reassignment_does_not_reuse_initializer() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@enum Color
            local colors = { red = "R" }
            ---@return Color
            local function get_color() return colors.red end
            ---@enum Stable
            local stable = { blue = "B" }
            ---@return Stable
            local function get_blue() return stable.blue end
            local alias = stable
            alias = get_blue()
            colors = get_color()
            for _, v in pairs(alias) do changed_alias = v end
            for _, v in pairs(colors) do changed_local = v end

            local obj = {
                ---@enum Mode
                modes = { pass = 1 }
            }
            ---@return Mode
            local function get_mode() return obj.modes.pass end
            obj.modes = get_mode()
            ---@type Mode
            local current = obj.modes
            for _, v in pairs(current) do changed_field = v end
            "#,
        );
        for name in ["changed_alias", "changed_local", "changed_field"] {
            assert_eq!(ws.expr_ty(name), LuaType::Unknown, "{name}");
        }
    }

    #[test]
    fn pairs_enum_table_field_definition_and_parent_replacement() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            local M = {}
            ---@enum Field
            M.modes = { pass = 1, drop = 2 }
            for k, _ in pairs(M.modes) do field_name = k end

            local constants = {}
            constants.defines = {
                ---@enum Nested
                modes = { pass = 1 }
            }
            ---@param replacement { modes: Nested }
            local function visit(replacement)
                constants.defines = replacement
                ---@type Nested
                local current = constants.defines.modes
                for _, v in pairs(current) do after_parent_write = v end
            end
            "#,
        );
        assert_eq!(ws.expr_ty("field_name"), ws.ty("'pass' | 'drop'"));
        assert_eq!(ws.expr_ty("after_parent_write"), LuaType::Unknown);
    }

    #[test]
    fn pairs_enum_table_unmodified_parent_and_export_controls() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "data.lua",
            r#"
            local constants = {}
            constants.defines = {
                ---@enum Mode
                modes = { pass = 1 }
            }
            local sub = constants.defines
            ---@type Mode
            local current = constants.defines.modes
            for _, v in pairs(current) do original = v end
            return constants
        "#,
        );
        ws.def(
            r#"
            local constants = require("data")
            local sub = constants.defines
            ---@type Mode
            local named = constants.defines.modes
            ---@type Mode
            local direct = require("data").defines.modes
            for _, v in pairs(named) do named_result = v end
            for _, v in pairs(direct) do direct_result = v end
            "#,
        );
        for name in ["original", "named_result", "direct_result"] {
            assert_eq!(ws.expr_ty(name), LuaType::DocIntegerConst(1), "{name}");
        }
    }

    #[test]
    fn pairs_enum_table_replaced_before_export() {
        for (write, expected) in [
            (
                "",
                LuaType::union(vec![
                    LuaType::DocIntegerConst(1),
                    LuaType::DocIntegerConst(2),
                ]),
            ),
            ("constants.defines.modes = replacement()", LuaType::Unknown),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def_file(
                "changed.lua",
                &format!(
                    r#"
            local constants = {{}}
            constants.defines = {{
                ---@enum Mode
                modes = {{ pass = 1, drop = 2 }}
            }}
            ---@return Mode
            local function replacement() return constants.defines.modes.pass end
            {write}
            constants.marker = 17
            return constants
            "#
                ),
            );
            ws.def(
                r#"
            local constants = require("changed")
            resolved_marker = constants.marker
            ---@type Mode
            local named = constants.defines.modes
            ---@type Mode
            local direct = require("changed").defines.modes
            local sub = constants.defines
            ---@type Mode
            local shortened = sub.modes
            for _, v in pairs(shortened) do shortened_result = v end
            for _, v in pairs(named) do named_result = v end
            for _, v in pairs(direct) do direct_result = v end
            "#,
            );
            assert_ne!(ws.expr_ty("resolved_marker"), LuaType::Unknown);
            assert_eq!(ws.expr_ty("shortened_result"), LuaType::Unknown);
            assert_eq!(ws.expr_ty("named_result"), expected);
            assert_eq!(ws.expr_ty("direct_result"), expected);
        }
    }

    #[test]
    fn pairs_enum_table_rejects_writes_through_subtable_aliases() {
        for (write, read) in [("constants.defines", "sub"), ("sub", "constants.defines")] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                local constants = {{}}
                constants.defines = {{
                    ---@enum Mode
                    modes = {{ pass = 1 }}
                }}
                local sub = constants.defines
                ---@return Mode
                local function scalar() return constants.defines.modes.pass end
                {write}.modes = scalar()
                ---@type Mode
                local current = {read}.modes
                for _, v in pairs(current) do stale = v end
                "#
            ));
            assert_eq!(ws.expr_ty("stale"), LuaType::Unknown, "write via {write}");
        }
    }

    #[test]
    fn pairs_enum_table_local_subtable_requires_full_static_path() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            local constants = {defines = {}}
            ---@enum Mode
            constants.defines.modes = {pass = 1}
            local sub = constants.defines
            local idx = "modes"
            ---@type Mode
            local full = constants.defines["modes"]
            ---@type Mode
            local short = sub.modes
            ---@type Mode
            local dynamic = constants.defines[idx]
            for _, v in pairs(full) do complete_path = v end
            for _, v in pairs(short) do incomplete_path = v end
            for _, v in pairs(dynamic) do computed_path = v end
            "#,
        );
        assert_eq!(ws.expr_ty("complete_path"), LuaType::DocIntegerConst(1));
        assert_eq!(ws.expr_ty("incomplete_path"), LuaType::Unknown);
        assert_eq!(ws.expr_ty("computed_path"), LuaType::Unknown);
    }

    #[test]
    fn pairs_enum_table_imported_subtable_requires_full_unmodified_path() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "data.lua",
            r#"
            local M = {}
            M.defines = {
                ---@enum Mode
                modes = { pass = 1 }
            }
            return M
            "#,
        );
        ws.def(
            r#"
            local data = require("data")
            local sub = data.defines
            ---@type Mode
            local short = sub.modes
            for _, v in pairs(short) do incomplete_path = v end
            "#,
        );
        // Known precision limit: the shortened path omits the exporting root.
        assert_eq!(ws.expr_ty("incomplete_path"), LuaType::Unknown);
        ws.def(
            r#"
            local data = require("data")
            local sub = data.defines
            sub.modes = data.defines.modes.pass
            ---@type Mode
            local current = data.defines.modes
            for _, v in pairs(current) do stale = v end
            "#,
        );
        assert_eq!(ws.expr_ty("stale"), LuaType::Unknown);
    }

    #[test]
    fn pairs_enum_table_dynamic_write_through_subtable_alias() {
        let definition = r#"
            local constants = {}
            constants.defines = {
                ---@enum Mode
                modes = { pass = 1 }
            }
        "#;
        for (imported, read) in [
            (false, "constants"),
            (true, "constants"),
            (true, r#"require("data")"#),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            let setup = if imported {
                ws.def_file("data.lua", &format!("{definition} return constants"));
                r#"local constants = require("data")"#
            } else {
                definition
            };
            ws.def(&format!(
                r#"
                {setup}
                local sub = constants.defines
                ---@param key string
                ---@param replacement Mode
                local function visit(key, replacement)
                    sub[key] = replacement
                    ---@type Mode
                    local current = {read}.defines.modes
                    for _, v in pairs(current) do stale = v end
                end
                "#
            ));
            assert_eq!(
                ws.expr_ty("stale"),
                LuaType::Unknown,
                "imported={imported}, {read}"
            );
        }
    }

    #[test]
    fn pairs_enum_table_method_receiver_identity() {
        for (setup, expected) in [
            ("local Widget = {}", LuaType::DocIntegerConst(1)),
            // An unresolved receiver may alias the table, even in a later function.
            ("", LuaType::Unknown),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                local constants = {{
                    ---@enum Mode
                    modes = {{ pass = 1 }}
                }}
                ---@type Mode
                local current = constants.modes
                for _, v in pairs(current) do observed = v end
                {setup}
                function Widget:init() self.modes = {{}} end
                "#
            ));
            assert_eq!(ws.expr_ty("observed"), expected, "{setup}");
        }
    }

    #[test]
    fn pairs_enum_table_requires_independent_parent_literals() {
        for (initializer, target, expected) in [
            ("{ defines = other }", "other.modes", LuaType::Unknown),
            ("{ defines = other }", "other[key]", LuaType::Unknown),
            (
                "{ defines = {} }",
                "other.modes",
                LuaType::DocIntegerConst(1),
            ),
            (
                "{ defines = {} }",
                "other[key]",
                LuaType::DocIntegerConst(1),
            ),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                local other = {{}}
                local constants = {initializer}
                ---@enum Mode
                constants.defines.modes = {{ pass = 1 }}
                ---@param key string
                ---@param replacement Mode
                local function visit(key, replacement)
                    {target} = replacement
                    ---@type Mode
                    local current = constants.defines.modes
                    for _, v in pairs(current) do observed = v end
                end
                "#
            ));
            assert_eq!(ws.expr_ty("observed"), expected, "{initializer} {target}");
        }
    }

    #[test]
    fn pairs_enum_table_known_limit_checks_only_the_definition_and_consumer() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "data.lua",
            r#"
            local M = {}
            M.defines = {
                ---@enum Mode
                modes = { pass = 1 }
            }
            return M
            "#,
        );
        ws.def_file("other.lua", r#"require("data").defines.modes = 2"#);
        ws.def(
            r#"
            local data = require("data")
            require("other")
            for _, v in pairs(data.defines.modes) do observed = v end
            "#,
        );
        // Known limit: this proof does not model side effects in a third module.
        assert_eq!(ws.expr_ty("observed"), LuaType::DocIntegerConst(1));
    }

    #[test]
    fn pairs_enum_table_sibling_writes_require_an_independent_literal() {
        for (sibling, expected) in [
            ("constants.defines", LuaType::Unknown),
            ("{}", LuaType::DocIntegerConst(1)),
        ] {
            for target in ["[key]", ".modes"] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                ws.def(&format!(
                    r#"
                    local constants = {{}}
                    constants.defines = {{
                        ---@enum Mode
                        modes = {{ pass = 1 }}
                    }}
                    constants.settings = {sibling}
                    ---@param key string
                    local function visit(key)
                        constants.settings{target} = false
                        ---@type Mode
                        local current = constants.defines.modes
                        for _, v in pairs(current) do observed = v end
                    end
                    "#
                ));
                assert_eq!(ws.expr_ty("observed"), expected, "{sibling} {target}");
            }
        }
    }

    #[test]
    fn pairs_enum_table_checks_root_constructor_and_entry_writes() {
        for (scope, field, write, expected) in [
            ("local", "", "", LuaType::DocIntegerConst(1)),
            ("", "", "", LuaType::Unknown),
            ("local", "[key] = false,", "", LuaType::Unknown),
            ("local", "", "constants.modes.pass = 5", LuaType::Unknown),
            ("local", "", "constants.modes[key] = 5", LuaType::Unknown),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                local key = get_key()
                {scope} constants = {{
                    ---@enum Mode
                    modes = {{ pass = 1 }},
                    {field}
                }}
                {write}
                ---@type Mode
                local current = constants.modes
                for _, v in pairs(current) do observed = v end
                "#
            ));
            assert_eq!(ws.expr_ty("observed"), expected, "{scope} {field} {write}");
        }
    }

    #[test]
    fn pairs_enum_table_direct_entry_write() {
        for (write, expected) in [
            ("", LuaType::DocIntegerConst(1)),
            ("colors.red = 5", LuaType::Unknown),
            ("Alias = colors; Alias.green = 3", LuaType::Unknown),
            ("local x; x, colors.red = 1, 2", LuaType::Unknown),
            ("local x; colors.red, x = f()", LuaType::Unknown),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                ---@enum Color
                local colors = {{ red = 1 }}
                {write}
                for _, v in pairs(colors) do changed = v end
            "#
            ));
            assert_eq!(ws.expr_ty("changed"), expected, "{write}");
        }
    }

    #[test]
    fn pairs_enum_table_named_entry_writes_through_aliases() {
        for (setup, write, read, ty) in [
            ("local alias = colors", "alias.red = 5", "colors", "Color"),
            (
                "local alias = (colors)",
                "alias.green = 3",
                "colors",
                "Color",
            ),
            ("local sub = obj.modes", "sub.pass = 5", "obj.modes", "Mode"),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                ---@enum Color
                local colors = {{ red = 1 }}
                local obj = {{
                    ---@enum Mode
                    modes = {{ pass = 1 }}
                }}
                {setup}
                {write}
                ---@type {ty}
                local current = {read}
                for _, v in pairs(current) do observed = v end
                "#
            ));
            assert_eq!(ws.expr_ty("observed"), LuaType::Unknown, "{write}");
        }
    }

    #[test]
    fn pairs_enum_table_imported_entry_writes() {
        for (write, expected) in [
            (
                r#"require("data").defines.modes.pass = 5"#,
                LuaType::Unknown,
            ),
            ("data.defines.modes.pass = 5", LuaType::Unknown),
            (
                "local sub = data.defines; sub.modes.pass = 5",
                LuaType::Unknown,
            ),
            (
                "local other = unrelated.items[idx]; other.pass = 5",
                LuaType::Unknown,
            ),
            (
                "local sub = data.defines[idx]; sub.pass = 5",
                LuaType::Unknown,
            ),
            (
                r#"
                ---@class Settings
                ---@field pass boolean

                ---@type table<string, Settings>
                local settings = {}
                ---@type Settings?
                local other = settings["some_key"]
                other.pass = true
                "#,
                LuaType::DocIntegerConst(1),
            ),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def_file(
                "data.lua",
                r#"
                local M = {}
                M.defines = {
                    ---@enum Mode
                    modes = { pass = 1 }
                }
                return M
            "#,
            );
            ws.def(&format!(
                r#"
                local data = require("data")
                {write}
                ---@type Mode
                local named = data.defines.modes
                ---@type Mode
                local direct = require("data").defines.modes
                for _, v in pairs(named) do named_result = v end
                for _, v in pairs(direct) do direct_result = v end
            "#
            ));
            for name in ["named_result", "direct_result"] {
                assert_eq!(ws.expr_ty(name), expected, "{write} {name}");
            }
        }
    }

    #[test]
    fn pairs_enum_table_inline_export_uses_ordinary_inference() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "inline.lua",
            r#"
            return {
                marker = 17,
                ---@enum Mode
                modes = { pass = 1 }
            }
        "#,
        );
        ws.def(
            r#"
            local data = require("inline")
            marker = data.marker
            ---@type Mode
            local current = data.modes
            for _, v in pairs(current) do observed = v end
        "#,
        );
        assert_ne!(ws.expr_ty("marker"), LuaType::Unknown);
        assert_eq!(ws.expr_ty("observed"), LuaType::Unknown);
    }

    #[test]
    fn pairs_enum_table_uncertain_entry_receiver() {
        for (write, expected) in [
            // Nested literal replacement and sibling controls.
            (
                "local t = { c = {} }; local a = t; a.c = colors; t.c.red = 5",
                LuaType::Unknown,
            ),
            (
                "local t = { c = {} }; local a = t; a.other = colors; t.c.red = 5",
                LuaType::DocIntegerConst(1),
            ),
            (
                "local u = { c = {} }; local key = 'c'; u[key] = colors; u.c.red = 5",
                LuaType::Unknown,
            ),
            (
                "local u = {}; u.c = {}; u.c.red = 5",
                LuaType::DocIntegerConst(1),
            ),
            // Unresolved roots and indirect aliases.
            ("local M = M or {}; M.foo = 1", LuaType::Unknown),
            ("getObj().x = 1", LuaType::Unknown),
            ("local o = getObj(); o.x = 1", LuaType::DocIntegerConst(1)),
            ("local o = getObj(); o.red = 1", LuaType::Unknown),
            ("function colors.red() end", LuaType::Unknown),
            (
                "local t = { c = {} }; local function set(o) o.c = colors end; set(t); t.c.red = 5",
                LuaType::Unknown,
            ),
            (
                "local t = { c = {} }; local function set(o) o.other = colors end; set(t); t.c.red = 5",
                LuaType::DocIntegerConst(1),
            ),
            (
                "local t = { d = colors }\n---@class Settings\n---@field red integer\n\n---@type Settings\nlocal sub = t.d\nsub.red = 5",
                LuaType::Unknown,
            ),
            (
                "local t = { c = colors }; local o = t or {}; o.c.green = 3",
                LuaType::Unknown,
            ),
            (
                "local cfg = unrelated.settings; cfg.timeout = 5",
                LuaType::Unknown,
            ),
            (
                "local function setup(opts) local o = opts; o.timeout = 5 end",
                LuaType::Unknown,
            ),
            // A new key on a bare parameter has no local alias evidence.
            (
                "local function setup(opts) opts.timeout = 5 end",
                LuaType::DocIntegerConst(1),
            ),
            (
                "local function setup(opts) local o = opts or {}; o.timeout = 5 end",
                LuaType::Unknown,
            ),
            // Computed writes on parameters and independent lists.
            (
                "local function add(list, v) list[#list + 1] = v end",
                LuaType::Unknown,
            ),
            (
                "local list = {}; list[#list + 1] = 1",
                LuaType::DocIntegerConst(1),
            ),
            // Conditional initialization, reassignments and alias chains.
            (
                "local r; if x then r = {} end; r.name = 'a'",
                LuaType::Unknown,
            ),
            (
                "local t = { c = colors }; local a = t.c; local b = a; local x; x = colors; local y = x",
                LuaType::DocIntegerConst(1),
            ),
            (
                "local t = { c = colors }; local a = t.c; local b = a; b.green = 3",
                LuaType::Unknown,
            ),
            (
                "local t = { c = colors }; local p = (t.c); p.green = 3",
                LuaType::Unknown,
            ),
            (
                "local x; x = colors; local y = x; y.green = 3",
                LuaType::Unknown,
            ),
            // The checker cannot exclude a caller passing colors to setup.
            (
                "local M = {}; function M.setup(opts) opts = opts or {}; opts.timeout = 5 end",
                LuaType::Unknown,
            ),
            (
                "local t = { c = colors }; local a = t.c; a.green = 3",
                LuaType::Unknown,
            ),
            (
                "local t = { c = colors }; local a = t[idx]; a.green = 3",
                LuaType::Unknown,
            ),
            (
                "local user_opts = {}; local opts = user_opts or {}; opts.timeout = 5",
                LuaType::DocIntegerConst(1),
            ),
            (
                "local alias = colors or {}; alias.green = 3",
                LuaType::Unknown,
            ),
            (
                "local alias; alias = colors; alias.green = 3",
                LuaType::Unknown,
            ),
            ("local t = { c = colors }; t.c.green = 3", LuaType::Unknown),
            (
                "local t = { c = {} }; t.c.green = 3",
                LuaType::DocIntegerConst(1),
            ),
            (
                "local alias = {}; alias = colors; alias.red = 5",
                LuaType::Unknown,
            ),
            (
                "local alias; alias = colors; alias.red = 5",
                LuaType::Unknown,
            ),
            ("local t = { c = colors }; t.c.red = 5", LuaType::Unknown),
            (
                "local t = { c = {} }; t.c.red = 5",
                LuaType::DocIntegerConst(1),
            ),
            // Implicit method receivers.
            (
                "function Cache:set(k, v) self.items[k] = v end",
                LuaType::Unknown,
            ),
            (
                "local Cache = { items = {} }; function Cache:set(k, v) self.items[k] = v end",
                LuaType::DocIntegerConst(1),
            ),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                ---@enum Color
                local colors = {{ red = 1 }}
                {write}
                for _, v in pairs(colors) do observed = v end
            "#
            ));
            assert_eq!(ws.expr_ty("observed"), expected, "{write}");
        }
    }

    #[test]
    fn pairs_enum_table_direct_module_export_uses_ordinary_inference() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "modes.lua",
            r#"
            ---@enum Mode
            local modes = { pass = 1 }
            return modes
        "#,
        );
        ws.def(
            r#"
            local modes = require("modes")
            for _, v in pairs(require("modes")) do observed = v end
            "#,
        );
        assert_ne!(ws.expr_ty(r#"require("modes")"#), LuaType::Unknown);
        assert_eq!(ws.expr_ty("observed"), LuaType::Unknown);
    }

    #[test]
    fn pairs_enum_table_alias_depth_is_bounded() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let mut source = String::from("---@enum Mode\nlocal alias0 = { pass = 1 }\n");
        for n in 1..=40 {
            source.push_str(&format!("local alias{n} = alias{}\n", n - 1));
        }
        source.push_str("for _, v in pairs(alias1) do near = v end\n");
        source.push_str("for _, v in pairs(alias40) do far = v end");
        ws.def(&source);
        assert_eq!(ws.expr_ty("near"), LuaType::DocIntegerConst(1));
        assert_eq!(ws.expr_ty("far"), LuaType::Unknown);
    }

    #[test]
    fn pairs_enum_table_write_cache_follows_edits() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        for (write, expected) in [
            ("", LuaType::DocIntegerConst(1)),
            ("colors.red = 2", LuaType::Unknown),
            ("", LuaType::DocIntegerConst(1)),
        ] {
            let file = ws.def_file("palette.lua", &format!(
                "---@enum Color\nlocal colors = {{ red = 1 }}\n{write}\nfor k, v in pairs(colors) do print(k, v) end\nfor k, v in pairs(colors) do print(k, v) end"
            ));
            let model = ws.analysis.semantic_model(file);
            let mut slots = 0;
            for decl in model
                .decls()
                .unwrap()
                .iter()
                .filter(|d| d.name == "k" || d.name == "v")
            {
                let ty = model.type_of_decl(&decl.id);
                if decl.name == "v" {
                    assert_eq!(ty.as_ref(), Some(&expected));
                }
                slots += 1;
            }
            assert_eq!(slots, 4);
            assert_eq!(model.cache.borrow().unmodified_enum_paths.len(), 1);
        }
    }

    #[test]
    fn pairs_enum_table_declared_field_does_not_hide_parent_alias() {
        for (setup, parent, expected) in [
            ("", "constants.defines", LuaType::Unknown),
            ("local a = {}; a = constants.defines", "a", LuaType::Unknown),
            (
                "local t = { d = constants.defines }",
                "t.d",
                LuaType::Unknown,
            ),
            ("local t = { d = {} }", "t.d", LuaType::DocIntegerConst(1)),
            ("", "{}", LuaType::DocIntegerConst(1)),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                local constants = {{}}
                constants.defines = {{
                    ---@enum Mode
                    modes = {{ pass = 1 }}
                }}
                ---@class Defs
                ---@field modes Mode

                {setup}
                ---@type Defs
                local sub = {parent}
                sub.modes = constants.defines.modes.pass
                ---@type Mode
                local current = constants.defines.modes
                for _, v in pairs(current) do saved = v end
            "#
            ));
            assert_eq!(ws.expr_ty("saved"), expected, "{setup} {parent}");
        }
    }

    #[test]
    fn pairs_enum_table_lookup_must_not_hide_a_stored_alias() {
        let direct = "local settings = { d = colors }";
        let computed = "local settings = {}\nsettings[id] = colors";
        let named = "---@type Settings\nlocal sub = settings.d";
        let indexed = "---@type Settings\nlocal sub = settings[id]";
        for (init, access, expected) in [
            (direct, "local sub = settings.d", LuaType::Unknown),
            (direct, named, LuaType::Unknown),
            (
                "local settings = {}\nlocal s2 = settings\ns2.d = colors",
                named,
                LuaType::Unknown,
            ),
            (
                "local settings = {}\nlocal s2 = settings\ns2.d = {red = 1}",
                named,
                LuaType::DocIntegerConst(1),
            ),
            (computed, indexed, LuaType::Unknown),
            // Pin the positive controls even on analyzers without implicit
            // class inference for a typed map lookup.
            (
                "local settings = { d = {red = 1} }",
                named,
                LuaType::DocIntegerConst(1),
            ),
            (
                "local settings = {}\nsettings[id] = {red = 1}",
                indexed,
                LuaType::DocIntegerConst(1),
            ),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                ---@class Settings
                ---@field red integer

                ---@enum Color
                local colors = {{ red = 1 }}
                local id = "d"
                ---@type table<string, Settings>
                {init}
                {access}
                sub.red = 5
                for _, v in pairs(colors) do observed = v end
            "#
            ));
            assert_eq!(ws.expr_ty("observed"), expected, "{init} {access}");
        }
    }

    #[test]
    fn pairs_enum_table_map_parent_alias() {
        for (write, expected) in [
            ("", LuaType::DocIntegerConst(1)),
            ("c2.other = holder", LuaType::DocIntegerConst(1)),
            ("c2.map = holder", LuaType::Unknown),
            ("c2[key] = holder", LuaType::Unknown),
            ("c2.map = { d = colors }", LuaType::Unknown),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                ---@class Settings
                ---@field red integer

                ---@enum Color
                local colors = {{ red = 1 }}
                local id, key = "d", "map"
                local holder = {{ d = colors }}
                local container = {{ map = {{}} }}
                local c2 = container
                {write}
                ---@type Settings
                local sub = container.map[id]
                sub.red = 5
                for _, v in pairs(colors) do observed = v end
            "#
            ));
            assert_eq!(ws.expr_ty("observed"), expected, "{write}");
        }
    }

    #[test]
    fn pairs_enum_table_several_dependent_lookups() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let mut source = String::from(
            r#"
            ---@class Settings
            ---@field red boolean

            ---@type table<integer, Settings>
            local lookup = {}
            ---@enum Color
            local colors = { red = 1 }
        "#,
        );
        for i in 0..40 {
            source.push_str(&format!("for _, v{i} in pairs(colors) do local other{i} = lookup[v{i}]; other{i}.red = true end\n"));
        }
        let file = ws.def(&source);
        let mut runs = Vec::new();
        for first in ["v0", "v39", "other0", "other39"] {
            let model = ws.analysis.semantic_model(file);
            let decls = model.decls().unwrap();
            let query = |name: &str| {
                model
                    .type_of_decl(&decls.iter().find(|d| d.name == name).unwrap().id)
                    .unwrap()
            };
            let initial = query(first);
            let all = (0..40)
                .map(|i| (query(&format!("v{i}")), query(&format!("other{i}"))))
                .collect::<Vec<_>>();
            assert_eq!(initial, query(first));
            assert_eq!(all[0].0, LuaType::DocIntegerConst(1));
            assert_eq!(model.cache.borrow().unmodified_enum_paths.len(), 1);
            assert!(
                all.windows(2).all(|pair| pair[0] == pair[1]),
                "{first} {all:?}"
            );
            runs.push(all);
        }
        assert!(runs.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn pairs_enum_table_dependent_receiver_is_order_independent() {
        for (use_value, expect_class) in [
            (
                "local other = make(v); other.red = 5; dependent = other",
                Some(false),
            ),
            (
                "local other = unknownLookup[v]; other.red = 5; dependent = other",
                Some(false),
            ),
            (
                "local other = lookup[v]; other.red = true; dependent = other",
                None,
            ),
            (
                "---@type Settings\nlocal other = lookup[v]; other.red = true; dependent = other",
                Some(true),
            ),
            (
                "visit(v, function(other) other.red = 5; dependent = other end)",
                Some(false),
            ),
        ] {
            let mut results = Vec::new();
            for first in ["loop_read", "dependent_read", "v", "other"] {
                let mut ws = VirtualWorkspace::new_with_init_std_lib();
                let file = ws.def(&format!(
                    r#"
                    ---@class Settings
                    ---@field red boolean

                    ---@type table<integer, Settings>
                    local lookup = {{}}
                    ---@enum Color
                    local colors = {{ red = 1 }}
                    ---@generic T
                    ---@param x T
                    ---@return T
                    local function make(x) return x end
                    ---@generic T
                    ---@param x T
                    ---@param f fun(arg:T)
                    local function visit(x, f) f(x) end
                    for _, v in pairs(colors) do
                        {use_value}
                        saved = v
                    end
                    local loop_read = saved
                    local dependent_read = dependent
                "#
                ));
                // Use one model so each read observes the same query cache.
                let model = ws.analysis.semantic_model(file);
                let decls = model.decls().unwrap();
                let query = |name: &str| {
                    let decl = decls.iter().find(|decl| decl.name == name).unwrap();
                    model.type_of_decl(&decl.id).unwrap()
                };
                let initial = query(first);
                let saved = query("loop_read");
                let dependent = query("dependent_read");
                assert_eq!(initial, query(first), "{use_value} {first}");
                // The inferred lookup depends on separate indexed-read support.
                // The verified map proves the loop value in either case.
                let class = matches!(dependent, LuaType::Ref(_));
                if let Some(expected) = expect_class {
                    assert_eq!(class, expected, "{use_value} {first}");
                }
                if !class {
                    assert_eq!(dependent, LuaType::Unknown);
                }
                if expect_class == Some(false) {
                    assert_eq!(saved, LuaType::Unknown);
                } else {
                    assert_eq!(saved, LuaType::DocIntegerConst(1));
                }
                results.push((saved, dependent, query("v"), query("other")));
            }
            assert!(
                results.windows(2).all(|pair| pair[0] == pair[1]),
                "{use_value} {results:?}"
            );
        }
    }

    #[test]
    fn pairs_enum_table_distinguishes_fields_of_typed_parameters() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class Settings
            ---@field pass boolean
            ---@field modes string

            ---@class Child: Settings

            local M = {
                ---@enum Mode
                modes = { pass = 1 }
            }
            ---@param s Settings
            ---@param child Child
            local function set(s, child)
                s.pass = true
                child.modes = "other"
            end
            ---@type Mode
            local current = M.modes
            for _, v in pairs(current) do saved = v end
        "#,
        );
        assert_eq!(ws.expr_ty("saved"), LuaType::DocIntegerConst(1));
    }

    #[test]
    fn pairs_enum_table_requires_a_direct_literal_definition() {
        for (prefix, write, expected) in [
            ("", "", LuaType::DocIntegerConst(1)),
            ("other or ", "", LuaType::Unknown),
            ("", "constants.defines.modes = 1", LuaType::Unknown),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                local constants = {{}}
                constants.defines = {prefix}{{
                    ---@enum Mode
                    modes = {{ pass = 1 }}
                }}
                ---@type Mode
                local current = constants.defines.modes
                for _, v in pairs(current) do observed = v end
                {write}
                "#
            ));
            assert_eq!(ws.expr_ty("observed"), expected, "{prefix} {write}");
        }
    }

    #[test]
    fn pairs_enum_table_local_initializer_and_independent_write() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            local obj = {
                ---@enum Mode
                modes = { pass = 1, drop = 2 }
            }
            local other = {}
            other.modes = false
            other[key] = false
            for k, v in pairs(obj.modes) do
                local_key = k
                local_value = v
            end
            "#,
        );
        assert_eq!(ws.expr_ty("local_key"), ws.ty("'pass' | 'drop'"));
        assert_eq!(
            ws.expr_ty("local_value"),
            LuaType::union(vec![
                LuaType::DocIntegerConst(1),
                LuaType::DocIntegerConst(2)
            ])
        );
    }

    #[test]
    fn pairs_enum_table_incremental_definition() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            local M = {}
            M.defines = {}
            ---@enum Mode
            M.defines.modes = { pass = 1, drop = 2 }
            ---@type Mode
            local modes = M.defines.modes
            for k, _ in pairs(modes) do field_key = k end
            "#,
        );
        assert_eq!(ws.expr_ty("field_key"), ws.ty("'pass' | 'drop'"));
    }

    #[test]
    fn pairs_enum_table_sibling_fields_are_independent() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            local M = {}
            M.defines = {}
            ---@enum Mode
            M.defines.modes = { pass = 1 }
            ---@enum Color
            M.defines.colors = { red = 2 }
            M.defines.version = 3
            ---@type Mode
            local modes = M.defines.modes
            ---@type Color
            local colors = M.defines.colors
            for _, v in pairs(modes) do mode_value = v end
            for _, v in pairs(colors) do color_value = v end
        "#,
        );
        assert_eq!(ws.expr_ty("mode_value"), LuaType::DocIntegerConst(1));
        assert_eq!(ws.expr_ty("color_value"), LuaType::DocIntegerConst(2));
    }

    #[test]
    fn pairs_enum_table_dynamic_write_must_target_the_path() {
        for (target, expected) in [
            ("defines", LuaType::Unknown),
            ("others", LuaType::DocIntegerConst(1)),
        ] {
            let mut ws = VirtualWorkspace::new_with_init_std_lib();
            ws.def(&format!(
                r#"
                local constants = {{ others = {{}} }}
                constants.defines = {{
                    ---@enum Mode
                    modes = {{ pass = 1 }}
                }}
                ---@param key string
                ---@param replacement Mode
                local function visit(key, replacement)
                    constants.{target}[key] = replacement
                    ---@type Mode
                    local current = constants.defines.modes
                    for _, v in pairs(current) do observed = v end
                end
                "#
            ));
            assert_eq!(ws.expr_ty("observed"), expected, "{target}");
        }
    }

    #[test]
    fn test_imported_pairs_value_uses_declaring_file() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        // Keep both literals at bytes 15..18 to exercise a syntax ID collision.
        ws.def_file("constants.lua", "return {pump = 0.5}");
        ws.def(
            r#"local marker = 'x'
            for key, value in pairs(require('constants')) do
                imported_value = value
            end
            "#,
        );
        assert_eq!(ws.expr_ty("imported_value"), LuaType::FloatConst(0.5));
    }

    #[test]
    fn test_imported_pairs_cyclic_modules() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "first.lua",
            r#"
            local result
            for key, value in pairs(require('second')) do
                result = value
            end
            return {first = result}
            "#,
        );
        ws.def_file(
            "second.lua",
            r#"
            local result
            for key, value in pairs(require('first')) do
                result = value
            end
            return {second = result}
            "#,
        );
        ws.def("for key, value in pairs(require('first')) do cycle_value = value end");
        assert_eq!(ws.expr_ty("cycle_value"), LuaType::Unknown);
    }

    #[test]
    fn test_imported_pairs_computed_key_uses_declaring_file() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file("codes.lua", "local code = 42\nreturn {[code] = 0.5}");
        ws.def(
            r#"
            local codes = require('codes')
            for key, value in pairs(codes) do
                imported_key = key
                imported_value = value
            end
            "#,
        );
        assert_eq!(ws.expr_ty("imported_key"), LuaType::IntegerConst(42));
        assert_eq!(ws.expr_ty("imported_value"), LuaType::FloatConst(0.5));
    }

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
