#[cfg(test)]
mod tests {
    use crate::handlers::hover::hover;
    use crate::handlers::test_lib::{ProviderVirtualWorkspace, VirtualHoverResult, check};
    use googletest::prelude::*;
    use lsp_types::HoverContents;

    #[gtest]
    fn test_hover_generic_index_signature_and_named_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
            ---@class Base<K, V>
            ---@field [K] V
            ---@class Record: Base<integer, string>
            ---@field integer boolean

            ---@type Record
            local <??>value"#,
            VirtualHoverResult {
                value: "```lua\nlocal value: Record {\n    integer: boolean,\n    [integer]: string,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    fn dedent(input: &str) -> String {
        let lines: Vec<&str> = input.lines().collect();
        let mut min_indent = usize::MAX;
        for line in &lines {
            if line.trim().is_empty() {
                continue;
            }
            let indent = line.chars().take_while(|c| *c == ' ').count();
            min_indent = min_indent.min(indent);
        }
        if min_indent == usize::MAX {
            return String::new();
        }
        let mut out = String::new();
        for (i, line) in lines.iter().enumerate() {
            let trimmed = if line.len() >= min_indent {
                &line[min_indent..]
            } else {
                line
            };
            out.push_str(trimmed);
            if i + 1 < lines.len() {
                out.push('\n');
            }
        }
        out.trim_start_matches('\n').trim_end().to_string()
    }

    #[gtest]
    fn test_negative_literal_hover_includes_sign_and_range() -> Result<()> {
        use crate::handlers::hover::hover;
        use lsp_types::{HoverContents, Position, Range};

        for (expression, expected) in [
            ("-1", "-1"),
            ("-1.5", "-1.5"),
            ("-0x10", "-16"),
            ("- 12", "-12"),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let source = format!("return {expression}");
            let file_id = ws.def(&source);
            for column in [7, source.len() as u32 - 1] {
                let result = hover(&ws.analysis, file_id, Position::new(0, column)).or_fail()?;
                let HoverContents::Markup(contents) = result.contents else {
                    return fail!("expected Markdown hover");
                };
                check!(verify_eq!(
                    contents.value,
                    format!("```lua\n{expected}\n```")
                ));
                check!(verify_eq!(
                    result.range,
                    Some(Range::new(
                        Position::new(0, 7),
                        Position::new(0, source.len() as u32)
                    ))
                ));
            }
        }
        Ok(())
    }

    #[gtest]
    fn test_negative_literal_hover_in_context() -> Result<()> {
        for (source, expected) in [
            (
                "local stop = {}\nstop.error_code = stop.error_code or stop.errorCode or -<??>1",
                "-1",
            ),
            ("return { value = -<??>1 }", "-1"),
            // UP089 keeps computed-key expressions on their own semantic path.
            ("return { [-<??>1] = true }", "-1"),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            check!(ws.check_hover(
                source,
                VirtualHoverResult {
                    value: format!("```lua\n{expected}\n```")
                }
            ));
        }
        Ok(())
    }

    #[gtest]
    fn test_negative_literal_hover_keeps_operand_boundaries() -> Result<()> {
        for source in [
            "return <??>1",
            "return 3 - <??>1",
            "return -<??>1 ^ 2",
            "return -(<??>1 + 2)",
            "return ~<??>1",
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            check!(ws.check_hover(
                source,
                VirtualHoverResult {
                    value: "```lua\n1\n```".to_string()
                }
            ));
        }
        Ok(())
    }

    #[gtest]
    fn test_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class <??>A
                ---@field a number
                ---@field b string
                ---@field c boolean
            "#,
            VirtualHoverResult {
                value:
                    "```lua\n(class) A {\n    a: number,\n    b: string,\n    c: boolean,\n}\n```"
                        .to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_class_index_signature() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Foo
                ---@field [integer] string

                ---@type Foo
                local <??>foo
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal foo: Foo {\n    [integer]: string,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_class_nil_type_key_hidden() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class <??>AAA
                ---@field [true] 1
                ---@field [nil] 2
            "#,
            VirtualHoverResult {
                value: "```lua\n(class) AAA {\n    [true]: integer = 1,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_right_to_left() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        // check!(ws.check_hover(
        //     r#"
        //         ---@class H4
        //         local m = {
        //             x = 1
        //         }

        //         ---@type H4
        //         local m1

        //         m1.x = {}
        //         m1.<??>x = {}
        //     "#,
        //     VirtualHoverResult {
        //         value: "```lua\n(field) x: integer = 1\n```".to_string(),
        //     },
        // ));

        check!(ws.check_hover(
            r#"
                ---@class Node
                ---@field x number
                ---@field right Node?

                ---@return Node
                local function createRBNode()
                end

                ---@type Node
                local node

                if node.right then
                else
                    node.<??>right = createRBNode()
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) right: Node\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                 ---@class Node1
                ---@field x number

                ---@return Node1
                local function createRBNode()
                end

                ---@type Node1?
                local node

                if node then
                else
                    <??>node = createRBNode()
                end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal node: Node1 {\n    x: number,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_nil() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class A
                ---@field a? number

                ---@type A
                local a

                local d = a.<??>a
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) a: number?\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_function_infer_return_val() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                local function <??>f(a, b)
                    a = 1
                end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function f(a, b)\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_hover_param_string() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@param n string doc
                function foo(<??>n)
                end
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    (parameter) n: string
                    ```

                    ---

                    doc
                    "#
                )
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_hover_param_func() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@param n fun():boolean doc
                function foo(<??>n)
                end
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    (parameter) n: fun() -> boolean
                    ```

                    ---

                    doc
                    "#
                )
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_generic_param_constraint_and_field_description() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Animal
                ---@field name string 名字
                ---@field age integer 年龄

                ---@generic T: Animal
                ---@param animal T
                function checkAnimal(<??>animal)
                    print(animal.age)
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(parameter) animal: T extends Animal\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class Animal
                ---@field name string 名字
                ---@field age integer 年龄

                ---@generic T: Animal
                ---@param animal T
                function checkAnimal(animal)
                    print(animal.<??>age)
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) age: integer\n```\n\n---\n\n年龄".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class Animal
                ---@field name string 名字
                ---@field age integer 年龄

                ---@generic T: Animal
                ---@param animal T?
                function checkAnimal(<??>animal)
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(parameter) animal: T?\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_special_alias_call_type_syntax() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class KeyofHoverShape
                ---@field name string

                ---@type keyof KeyofHoverShape
                local <??>key
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal key: \"name\"\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class IndexHoverShape
                ---@field name string

                ---@type IndexHoverShape["name"]
                local <??>value
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal value: string\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class GenericIndexHoverShape
                ---@field name string

                ---@alias GenericIndexHoverPick<K extends keyof T, T> T[K]

                ---@type GenericIndexHoverPick<"name", GenericIndexHoverShape>
                local <??>value
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal value: string\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class ExtendsHoverShape
                ---@field name string

                ---@type ExtendsHoverShape extends table and number or string
                local <??>is_table
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal is_table: number\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@alias AB<??>C<K extends keyof T, T> T[K]
            "#,
            VirtualHoverResult {
                value: "```lua\n(alias) ABC<K extends keyof T, T> = T[K]\n```".to_string(),
            },
        ));

        check!(
            ws.check_hover(
                r#"
                ---@alias Co<??>py<T> { readonly [K in keyof T]?: T[K] }
            "#,
                VirtualHoverResult {
                    value: "```lua\n(alias) Copy<T> = { readonly [K in keyof T]?: T[K]; }\n```"
                        .to_string(),
                },
            )
        );

        check!(
            ws.check_hover(
                r#"
                ---@class BoxHoverShape
                ---@field name string

                ---@class BoxHoverShape<??>Box<K extends keyof BoxHoverShape, T>
                ---@field value T
            "#,
                VirtualHoverResult {
                    value:
                        "```lua\n(class) BoxHoverShapeBox<K extends keyof BoxHoverShape, T>\n```"
                            .to_string(),
                },
            )
        );
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_narrowed_function_type() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@param n integer|fun():boolean
                function _G.foo(n)
                    local f = n
                    if type(f) ~= 'function' then
                        f = function()
                            return true
                        end
                    end
                    local _ = <??>f
                end
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    (parameter) n: fun() -> boolean
                    ```
                    "#
                ),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_decl_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Buff.AddData
                ---@field pulse? number 心跳周期

                ---@type Buff.AddData
                local data

                data.pu<??>lse
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) pulse: number?\n```\n\n&nbsp;&nbsp;in class `Buff.AddData`\n\n---\n\n心跳周期".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_issue_535() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@type table<string, number>
                local t

                ---@class T1
                local a

                function a:init(p)
                    self._c<??>fg = t[p]
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) _cfg: number\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@type table<string, number>
                local t = {}
                ---@class T2
                local a = {}

                function a:init(p)
                    self._cfg = t[p]
                end

                ---@param p T2
                function fun(p)
                    local x = p._c<??>fg
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) _cfg: number\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_signature_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                -- # A
                local function a<??>bc()
                end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function abc()\n```\n\n---\n\n# A".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_class_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---A1
                ---@class AB<??>C
                ---A2
            "#,
            VirtualHoverResult {
                value: "```lua\n(class) ABC\n```\n\n---\n\nA1".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_class_bound_local_decl_description() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                --- This is the MyModule documentation.
                --- It should appear when hovering over MyModule.
                --- @class MyModule
                local My<??>Module
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    local MyModule: MyModule
                    ```

                    ---

                    This is the MyModule documentation.
                    It should appear when hovering over MyModule.
                    "#,
                ),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_class_bound_member_description() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                --- @class MyModule
                local MyModule = {}

                --- This is the SubModule documentation.
                --- It should appear when hovering over SubModule.
                --- @class MyModule.SubModule
                MyModule.Sub<??>Module = {}
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    (field) SubModule: MyModule.SubModule
                    ```

                    ---

                    This is the SubModule documentation.
                    It should appear when hovering over SubModule.
                    "#,
                ),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_attribute_hover_uses_arg_types() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class custom_attribute: Attribute
                ---@overload fun(value: string)
                ---@overload fun(value: integer)

                ---@[custom_at<??>tribute(1)]
                local a
            "#,
            VirtualHoverResult {
                value: "```lua\n(class) custom_attribute(value: integer)\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_alias_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@alias Tes<??>Alias
                ---| 'A' # A1
                ---| 'B' # A2
            "#,
            VirtualHoverResult {
                value: "```lua\n(alias) TesAlias = (\"A\"|\"B\")\n    | \"A\" -- A1\n    | \"B\" -- A2\n\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_type_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                local export = {
                    ---@type number? activeSub
                    vvv = nil
                }

                export.v<??>vv
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) vvv: number?\n```\n\n---\n\nactiveSub".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_field_key() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class ObserverParams
                ---@field next fun() # 测试

                ---@param params fun() | ObserverParams
                function test(params)
                end
            "#,
        );
        check!(ws.check_hover(
            r#"
                test({
                    <??>next = function()
                    end
                })
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) ObserverParams.next()\n```\n\n---\n\n测试".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_field_key_for_generic() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class ObserverParams<T>
                ---@field next fun() # 测试

                ---@generic T
                ---@param params fun() | ObserverParams<T>
                function test(params)
                end
            "#,
        );
        check!(ws.check_hover(
            r#"
                test({
                    <??>next = function()
                    end
                })
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) ObserverParams.next()\n```\n\n---\n\n测试".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_before_dot_returns_object_info() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class Node
                ---@field field number?
                ---@field method fun(self: Node)

                ---@type Node
                node = {}

                function node.method() end
            "#,
        );

        check!(ws.check_hover(
            r#"
                node<??>.field = nil
            "#,
            VirtualHoverResult {
                value: "```lua\n(global) node: Node {\n    field: number?,\n    method: function,\n}\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                node<??>:method()
            "#,
            VirtualHoverResult {
                value: "```lua\n(global) node: Node {\n    field: number?,\n    method: function,\n}\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                node<??>["key"] = "value"
            "#,
            VirtualHoverResult {
                value: "```lua\n(global) node: Node {\n    field: number?,\n    method: function,\n}\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                node["key"<??>] = "value"
            "#,
            VirtualHoverResult {
                value: "\"key\"".to_string(),
            },
        ));

        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_see_tag() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                --- Description
                ---
                --- @see a.b.c
                local function te<??>st() end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function test()\n```\n\n---\n\nDescription\n\n---\n\n@*see* a.b.c".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                --- Description
                ---
                --- @see a.b.c see description
                local function te<??>st() end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function test()\n```\n\n---\n\nDescription\n\n---\n\n@*see* a.b.c see description".to_string(),
            },
        ));

        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_other_tag() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                --- Description
                ---
                --- @xyz content
                local function te<??>st() end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function test()\n```\n\n---\n\nDescription\n\n---\n\n@*xyz* content".to_string(),
            },
        ));

        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_class_with_nil() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@class A
            ---@field aAnnotation? string a标签

            ---@class B
            ---@field bAnnotation? string b标签
            "#,
        );
        check!(ws.check_hover(
            r#"
            ---@type A|B|nil
            local defaultOpt = {
                aAnnota<??>tion = "a",
            }
            "#,
            VirtualHoverResult {
                value:
                    "```lua\n(field) aAnnotation: string = \"a\"\n```\n\n---\n\na标签".to_string(),
            },
        ));

        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_right_expr() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                local max = 0
                local key
                if type(key) ~= "number" then
                    return false
                end
                m<??>ax = key
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal max: integer\n```".to_string(),
            },
        ));

        Ok(())
    }

    /// A field of a generic class must be projected through the prefix's type arguments at the use
    /// site: `@field aaa T` + `MyTable<int>` shows `integer`, not the declaration-site `T`.
    #[gtest]
    fn test_hover_generic_field_access_projected() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class MyTable<T>
                ---@field aaa T
                ---@field bbb T

                local c ---@type MyTable<int>

                print(c.<??>aaa)
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) aaa: integer\n```".to_string(),
            },
        ));
        check!(ws.check_hover(
            r#"
                ---@class MyTable<T>
                ---@field aaa T
                ---@field bbb T

                local c ---@type MyTable<int>

                local x = c.<??>bbb
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) bbb: integer\n```".to_string(),
            },
        ));
        Ok(())
    }

    /// Generic arguments keep their parameter positions: `Pair<int, string>.second` is `string`.
    #[gtest]
    fn test_hover_generic_field_access_projected_multi_param() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Pair<T, U>
                ---@field first T
                ---@field second U

                local p ---@type Pair<int, string>

                print(p.<??>second)
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) second: string\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[test]
    fn test_class_method_self_field_hover() {
        let mut ws = ProviderVirtualWorkspace::new();
        let (source, position) = ProviderVirtualWorkspace::handle_file_content(
            r#"
            ---@class <??>LinkedTableA
            local M

            function M:init()
                self.a = 1
            end
            "#,
        )
        .unwrap();
        let file_id = ws.def(&source);
        let result = hover(&ws.analysis, file_id, position).expect("class hover");
        let HoverContents::Markup(content) = result.contents else {
            panic!("expected markup hover");
        };
        assert!(content.value.contains("a: integer"), "{}", content.value);
    }

    /// #1320: docs written above a `---@field` are that field's description.
    #[gtest]
    fn test_hover_field_doc_above_tag() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class A
                ---Above a1.
                ---@field a1 boolean

                ---@type A
                local a = {}
                print(a.<??>a1)
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) a1: boolean\n```\n\n---\n\nAbove a1.".to_string(),
            },
        ));
        check!(
            ws.check_hover(
                r#"
                ---@class C
                ---Above c1.
                ---@field c1 boolean same line c1

                ---@type C
                local c = {}
                print(c.<??>c1)
            "#,
                VirtualHoverResult {
                    value: "```lua\n(field) c1: boolean\n```\n\n---\n\nAbove c1.\n\nsame line c1"
                        .to_string(),
                },
            )
        );
        Ok(())
    }

    /// A workspace global class must extend the matching stdlib module instead
    /// of replacing it, including modules whose stdlib class is named
    /// differently (`os`/`oslib`, `table`/`tablelib`, ...).
    #[gtest]
    fn test_hover_merges_stdlib_with_workspace_class() -> Result<()> {
        let modules = [
            ("os", "date"),
            ("table", "insert"),
            ("math", "abs"),
            ("io", "open"),
            ("package", "searchpath"),
            ("coroutine", "create"),
            ("debug", "traceback"),
            ("utf8", "len"),
            ("string", "format"),
        ];
        for with_assignment in [false, true] {
            let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
            let mut sources = Vec::new();
            for (module, _) in modules {
                let mut source =
                    format!("---@meta\n---@class {module}\n---@field custom_extra fun(): string\n");
                if with_assignment {
                    source.push_str(&format!("\n---@type {module}\n{module} = {{}}\n"));
                }
                ws.def_file(&format!("{module}.lua"), &source);
                sources.push((module, source));
            }

            for ((module, std_member), _) in modules.into_iter().zip(sources) {
                for expected in [std_member, "custom_extra"] {
                    let block = format!("local x = {module}.<??>{expected}");
                    let (content, position) =
                        ProviderVirtualWorkspace::handle_file_content(&block).unwrap();
                    let file_id = ws.def(&content);
                    let result = hover(&ws.analysis, file_id, position).unwrap_or_else(|| {
                        panic!(
                            "expected hover for {module}.{expected} \
                             (assignment: {with_assignment})"
                        )
                    });
                    let HoverContents::Markup(content) = result.contents else {
                        panic!("expected markup hover for {module}.{expected}");
                    };
                    assert!(
                        content.value.contains(expected),
                        "hover for {module}.{expected} lost the member\n\
                         (assignment: {with_assignment}):\n{}",
                        content.value
                    );
                    if expected == "custom_extra" {
                        assert!(
                            content.value.contains("-> string"),
                            "hover for {module}.{expected} lost its return type\n\
                             (assignment: {with_assignment}):\n{}",
                            content.value
                        );
                    } else {
                        assert!(
                            content.value.contains("function") || content.value.contains("fun("),
                            "hover for {module}.{expected} is not a function signature\n\
                             (assignment: {with_assignment}):\n{}",
                            content.value
                        );
                    }
                    assert!(
                        !content.value.contains("unknown"),
                        "hover for {module}.{expected} became unknown\n\
                         (assignment: {with_assignment}):\n{}",
                        content.value
                    );
                }
            }
        }
        Ok(())
    }

    #[gtest]
    fn test_quoted_field_key_hover() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class tarantool
                ---@field [<??>"package"] string The package name.
            "#,
            VirtualHoverResult {
                value:
                    "```lua\n(field) package: string\n```\n\n---\n\nThe package name.".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_quoted_field_type_hover_stays_literal() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class C
                ---@field kind "po<??>int"
                ---@type C
                local c = {}
            "#,
            VirtualHoverResult {
                value: "\"point\"".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn callback_member_hover_does_not_use_enclosing_table_context() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Settings
                ---@field count integer
                ---@alias Handler fun(settings: Settings)
                ---@class Handlers
                ---@field count string
                ---@field change Handler
                ---@type Handlers
                local handlers = {
                    ---@type Handler
                    change = function(settings) settings.<??>count = 1 end,
                }
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) count: integer = 1\n```".to_string(),
            },
        ));
        Ok(())
    }
    #[gtest]
    fn callback_member_read_hover_does_not_use_enclosing_table_context() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Settings
                ---@field count integer
                ---@alias Handler fun(settings: Settings)
                ---@class Handlers
                ---@field count string
                ---@field change Handler
                ---@type Handlers
                local handlers = {
                    ---@type Handler
                    change = function(settings) return settings.<??>count end,
                }
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) count: integer\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn value_member_hover_does_not_use_enclosing_table_context() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Settings
                ---@field count integer
                ---@type Settings
                local settings
                ---@class Container
                ---@field count string
                ---@field value integer
                ---@type Container
                local container = { value = settings.<??>count }
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) count: integer\n```".to_string(),
            },
        ));
        Ok(())
    }
}

#[cfg(test)]
mod member_use_site {
    use crate::handlers::{hover::hover, test_lib::ProviderVirtualWorkspace};
    use lsp_types::HoverContents;

    fn text(definitions: &str, source: &str, separate: bool) -> String {
        let mut ws = ProviderVirtualWorkspace::new();
        let source = if separate {
            ws.def(definitions);
            source.to_owned()
        } else {
            format!("{definitions}\n{source}")
        };
        let (content, position) = ProviderVirtualWorkspace::handle_file_content(&source).unwrap();
        let file = ws.def(&content);
        let result = hover(&ws.analysis, file, position).unwrap();
        let HoverContents::Markup(markup) = result.contents else {
            panic!("markup required")
        };
        markup.value
    }

    const DEFINITIONS: &str = r#"
    ---@class Train
    local Train = {
        ---Count stored items.
        ---@param item? string
        ---@return integer
        get_count = function(item) end,
    }
    ---@class Stop
    ---@field train Train? The parked train.
    "#;

    #[test]
    fn narrowed_member_hover_uses_read_type() {
        for separate in [false, true] {
            let result = text(
                DEFINITIONS,
                r#"
            ---@param stop Stop
            local function test(stop)
                if stop.train then
                    print(stop.<??>train)
                end
            end
            "#,
                separate,
            );
            assert!(result.contains("train: Train\n"), "{separate}: {result}");
            assert!(result.contains("The parked train."), "{result}");
        }
    }

    #[test]
    fn narrowed_member_hover_preserves_method_documentation() {
        for separate in [false, true] {
            let result = text(
                DEFINITIONS,
                r#"
            ---@param stop Stop
            local function test(stop)
                if stop.train then
                    stop.train.<??>get_count('iron')
                end
            end
            "#,
                separate,
            );
            assert!(result.contains("get_count"), "{separate}: {result}");
            assert!(result.contains("Count stored items."), "{result}");
            assert!(result.contains("item"), "{result}");
            assert!(result.contains("integer"), "{result}");
        }
    }
    #[test]
    fn member_hover_keeps_unguarded_and_write_contracts() {
        for body in [
            "print(stop.<??>train)",
            "if stop.train then stop.<??>train = nil end",
        ] {
            let source = format!("---@param stop Stop\nlocal function test(stop)\n{body}\nend");
            let result = text(DEFINITIONS, &source, true);
            assert!(result.contains("train: Train?"), "{result}");
        }
        let result = text(
            DEFINITIONS,
            r#"
        ---@param stop Stop
        local function test(stop)
            if not stop.train then print(stop.<??>train) end
        end
        "#,
            true,
        );
        assert!(!result.contains("train: Train\n"), "{result}");
    }

    #[test]
    fn nullable_receiver_identity_does_not_remove_nil_diagnostic() {
        use emmylua_code_analysis::{DiagnosticCode, VirtualWorkspace};
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::NeedCheckNil,
            &format!(
                r#"
        {DEFINITIONS}
        ---@param stop Stop
        local function test(stop)
            stop.train.get_count('iron')
        end
        "#
            )
        ));
    }

    #[test]
    fn optional_field_marker_does_not_override_casts() {
        let definitions = format!(
            "{}\n---@class Platform\n",
            DEFINITIONS.replace("@field train Train?", "@field train? Train|Platform")
        );
        for separate in [false, true] {
            for body in [
                "---@cast stop.train Train\nprint(stop.<??>train)",
                "---@cast stop.train Train\nlocal callback = function() print(stop.<??>train) end",
            ] {
                let source = format!("---@param stop Stop\nlocal function test(stop)\n{body}\nend");
                let result = text(&definitions, &source, separate);
                assert!(
                    result.contains("train: Train\n"),
                    "{separate} {body}: {result}"
                );
                assert!(result.contains("The parked train."), "{result}");
            }
        }
    }

    #[test]
    fn optional_field_marker_does_not_override_guards() {
        let definitions = DEFINITIONS.replace("@field train Train?", "@field train? Train");
        for separate in [false, true] {
            for body in [
                "if stop.train then print(stop.<??>train) end",
                "assert(stop.train)\nprint(stop.<??>train)",
                "if stop.train ~= nil then print(stop.<??>train) end",
            ] {
                let source = format!("---@param stop Stop\nlocal function test(stop)\n{body}\nend");
                let result = text(&definitions, &source, separate);
                assert!(
                    result.contains("train: Train\n"),
                    "{separate} {body}: {result}"
                );
            }
        }
    }

    #[test]
    fn optional_field_marker_preserves_nullable_reads() {
        let definitions = DEFINITIONS.replace("@field train Train?", "@field train? Train");
        for separate in [false, true] {
            for body in [
                "print(stop.<??>train)",
                "---@cast stop.train Train?\nprint(stop.<??>train)",
                "if stop.train then print(stop.train) end\nprint(stop.<??>train)",
            ] {
                let source = format!("---@param stop Stop\nlocal function test(stop)\n{body}\nend");
                let result = text(&definitions, &source, separate);
                assert!(
                    result.contains("train: Train?\n"),
                    "{separate} {body}: {result}"
                );
            }
        }
    }

    #[test]
    fn optional_field_declaration_retains_marker() {
        let definitions = DEFINITIONS.replace("@field train Train?", "@field <??>train? Train");
        let result = text("", &definitions, false);
        assert!(result.contains("train: Train?\n"), "{result}");
    }

    #[test]
    fn optional_generic_field_uses_read_nullability() {
        let definitions = format!("{DEFINITIONS}\n---@class Box<T>\n---@field value? T\n");
        for (body, expected) in [
            ("print(box.<??>value)", "value: Train?\n"),
            (
                "if box.value then print(box.<??>value) end",
                "value: Train\n",
            ),
        ] {
            let source = format!("---@param box Box<Train>\nlocal function test(box)\n{body}\nend");
            let result = text(&definitions, &source, true);
            assert!(result.contains(expected), "{result}");
        }
    }

    #[test]
    fn optional_field_cast_to_nil_does_not_append_question_mark() {
        let definitions = DEFINITIONS.replace("@field train Train?", "@field train? Train");
        let result = text(
            &definitions,
            "---@param stop Stop\nlocal function test(stop)\n---@cast stop.train nil\nprint(stop.<??>train)\nend",
            true,
        );
        assert!(result.contains("train: nil\n"), "{result}");
    }

    #[test]
    fn optional_callable_field_keeps_signature_rendering() {
        let result = text(
            "---@class Callbacks\n---@field on_count? fun(): integer Count stored items.",
            "---@param callbacks Callbacks\nlocal function test(callbacks)\nlocal callback = callbacks.<??>on_count\nend",
            true,
        );
        assert!(
            result.contains("(field) on_count: (fun() -> integer)?"),
            "{result}"
        );
        assert!(result.contains("Count stored items."), "{result}");
    }

    #[test]
    fn work_optional_field_flow_boundaries() {
        let definitions = DEFINITIONS.replace("@field train Train?", "@field train? Train");
        for (body, expected) in [
            (
                "if not stop.train then return end\nprint(stop.<??>train)",
                "train: Train\n",
            ),
            (
                "if stop.train then print(other.<??>train) end",
                "train: Train?\n",
            ),
            (
                "if stop.train then stop.train = nil\nprint(stop.<??>train) end",
                "train: nil\n",
            ),
        ] {
            let source = format!(
                "---@param stop Stop\n---@param other Stop\nlocal function test(stop, other)\n{body}\nend"
            );
            for generic in [false, true] {
                let (definitions, source) = if generic {
                    (
                        definitions
                            .replace("class Stop", "class Stop<T>")
                            .replace("train? Train", "train? T"),
                        source.replace(" Stop", " Stop<Train>"),
                    )
                } else {
                    (definitions.clone(), source.clone())
                };
                let result = text(&definitions, &source, true);
                assert!(
                    result.contains(expected),
                    "generic={generic} {body}: {result}"
                );
            }
        }
    }
}

#[cfg(test)]
mod dictionary_use_site {
    use crate::handlers::{
        hover::{hover, render::humanize},
        test_lib::ProviderVirtualWorkspace,
    };
    use emmylua_code_analysis::LuaType;
    use emmylua_parser::{LuaAstNode, LuaIndexExpr};
    use lsp_types::HoverContents;

    const DEFINITIONS: &str = r#"
    ---@alias HoverDictionaryValue string|boolean|number|table
    ---@class HoverDictionaryElement
    ---@field tags table<string, HoverDictionaryValue?>
    local HoverDictionaryElement = {}
    "#;

    fn check(body: &str, expected_read: Option<LuaType>, expected_hover: Option<&str>) {
        let source = format!(
            "{DEFINITIONS}\n---@param elem HoverDictionaryElement\n---@param other HoverDictionaryElement\nlocal function probe(elem, other)\n{body}\nend"
        );
        let mut ws = ProviderVirtualWorkspace::new();
        let offset = source.find("<??>").unwrap() as u32;
        let (content, position) = ProviderVirtualWorkspace::handle_file_content(&source).unwrap();
        let file = ws.def(&content);
        let model = ws.analysis.semantic_model(file);
        let token = model
            .chunk()
            .unwrap()
            .syntax()
            .token_at_offset(offset.into())
            .right_biased()
            .unwrap();
        let index = LuaIndexExpr::cast(token.parent().unwrap()).unwrap();
        let info = model.semantic_info(token.clone().into()).unwrap();
        assert!(
            info.decl.is_none(),
            "dictionary read must exercise no-member-ID path: {:?}",
            info.decl
        );
        if let Some(expected_read) = expected_read {
            assert_eq!(
                model.type_of_expr_at(index.get_syntax_id(), index.get_position()),
                expected_read,
                "semantic read must already be narrowed"
            );
            assert_ne!(
                info.typ, expected_read,
                "raw semantic type must differ from the flow read"
            );
        }
        let expected = expected_hover
            .map(str::to_owned)
            .unwrap_or_else(|| humanize(&model, &info.typ));
        let result = hover(&ws.analysis, file, position).unwrap();
        let HoverContents::Markup(markup) = result.contents else {
            panic!("markup required")
        };
        assert_eq!(markup.value, format!("```lua\n{expected}\n```"), "{body}");
    }

    #[test]
    fn dictionary_index_hover_uses_table_flow_without_member_id() {
        check(
            "---@cast elem.tags.handler table\nlocal observed = elem.tags.<??>handler",
            Some(LuaType::Table),
            Some("table"),
        );
    }

    #[test]
    fn dictionary_index_hover_uses_number_flow_without_member_id() {
        check(
            "---@cast elem.tags.handler number\nlocal observed = elem.tags.<??>handler",
            Some(LuaType::Number),
            Some("number"),
        );
    }

    #[test]
    fn dictionary_index_hover_preserves_unrelated_reads() {
        for body in [
            "local observed = elem.tags.<??>handler",
            "---@cast elem.tags.different table\nlocal observed = elem.tags.<??>handler",
            "---@cast other.tags.handler table\nlocal observed = elem.tags.<??>handler",
        ] {
            check(body, None, None);
        }
    }

    #[test]
    fn dictionary_index_write_hover_retains_its_contract() {
        let mut results = Vec::new();
        for cast in ["", "---@cast elem.tags.handler table\n"] {
            let source = format!(
                "{DEFINITIONS}\n---@param elem HoverDictionaryElement\nlocal function probe(elem)\n{cast}elem.tags.<??>handler = nil\nend"
            );
            let mut ws = ProviderVirtualWorkspace::new();
            let (content, position) =
                ProviderVirtualWorkspace::handle_file_content(&source).unwrap();
            let file = ws.def(&content);
            let HoverContents::Markup(markup) =
                hover(&ws.analysis, file, position).unwrap().contents
            else {
                panic!("markup required")
            };
            results.push(markup.value);
        }
        assert_eq!(results[0], results[1]);
    }
}

#[test]
fn test_copied_union_member_hover_keeps_projected_nil() {
    use crate::handlers::test_lib::{ProviderVirtualWorkspace, VirtualHoverResult};
    for (declaration, use_site) in [
        ("<??>player_index", "player_index"),
        ("player_index", "<??>player_index"),
    ] {
        let source = format!(
            r#"
        ---@class HoverProjectionPresent
        ---@field player_index integer
        local Present = {{}}
        ---@class HoverProjectionAbsent
        local Absent = {{}}
        ---@alias HoverProjectionEvent<T> T|HoverProjectionAbsent
        ---@param event HoverProjectionEvent<HoverProjectionPresent>
        local function handler(event)
            local {declaration} = event.player_index
            print({use_site})
        end
        "#
        );
        let mut ws = ProviderVirtualWorkspace::new();
        ws.check_hover(
            &source,
            VirtualHoverResult {
                value: "```lua\n(field) player_index: integer?\n```".to_string(),
            },
        )
        .unwrap();
    }
}

#[cfg(test)]
mod contextual_dictionary_callback_integration {
    use crate::handlers::hover::hover;
    use crate::handlers::test_lib::ProviderVirtualWorkspace;
    use lsp_types::HoverContents;

    #[test]
    fn strict_dictionary_callback_context_stays_out_of_member_hover() {
        for strict in [false, true] {
            for annotation in ["", "---@type Handler"] {
                let mut ws = ProviderVirtualWorkspace::new();
                let mut config = ws.analysis.get_emmyrc().as_ref().clone();
                config.strict.table_index = strict;
                ws.analysis.update_config(std::sync::Arc::new(config));
                let source = format!(
                    r#"
                    ---@class Settings
                    ---@field count integer
                    ---@alias Handler fun(settings: Settings, name: string)
                    ---@type table<string, Handler>
                    local handlers = {{
                        {annotation}
                        ['example-setting'] = function(settings, name) settings.<??>count = 1 end,
                    }}
                "#
                );
                let (source, position) =
                    ProviderVirtualWorkspace::handle_file_content(&source).unwrap();
                let file = ws.def(&source);
                let result = hover(&ws.analysis, file, position).unwrap();
                let HoverContents::Markup(markup) = result.contents else {
                    panic!("expected markup")
                };
                assert!(markup.value.contains("count: integer"), "{}", markup.value);
                assert!(!markup.value.contains("Handler"), "{}", markup.value);
            }
        }
    }
}
