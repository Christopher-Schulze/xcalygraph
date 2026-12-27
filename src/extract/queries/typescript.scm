; TypeScript facts for the extraction engine (src/extract/engine.rs capture convention).

((lexical_declaration (variable_declarator name: (identifier) @name) @definition.constant) @_top (#parent? @_top "program"))
((export_statement (lexical_declaration (variable_declarator name: (identifier) @name) @definition.constant)) @_top (#parent? @_top "program"))
; `declare const api: Api`: a value another file or the host provides.
((ambient_declaration [(lexical_declaration (variable_declarator name: (identifier) @name) @definition.constant) (variable_declaration (variable_declarator name: (identifier) @name) @definition.constant)]) @_top (#parent? @_top "program"))
((export_statement (ambient_declaration [(lexical_declaration (variable_declarator name: (identifier) @name) @definition.constant) (variable_declaration (variable_declarator name: (identifier) @name) @definition.constant)])) @_top (#parent? @_top "program"))
; Each shorthand binding is a separate exported declaration, not the factory's implementation.
((lexical_declaration (variable_declarator name: [(object_pattern) (array_pattern)] @name @definition.constant)) @_top (#parent? @_top "program"))
((export_statement (lexical_declaration (variable_declarator name: [(object_pattern) (array_pattern)] @name @definition.constant))) @_top (#parent? @_top "program"))
(function_declaration name: (identifier) @name) @definition.function
; Bound at engine collection to `it`, `test` and direct `it.each`, with a decoded string title.
(call_expression
  function: (identifier) @test.callee
  arguments: (arguments (string) @test.title . [(function_expression) (arrow_function)] .)) @test.declaration
(call_expression
  function: (call_expression
    function: (member_expression
      object: (identifier) @test.object
      property: (property_identifier) @test.callee))
  arguments: (arguments (string) @test.title . [(function_expression) (arrow_function)] .)) @test.declaration
(function_declaration return_type: (type_annotation (_) @return.type)) @return
(generator_function_declaration name: (identifier) @name) @definition.function
(function_signature name: (identifier) @name) @definition.function
((lexical_declaration (variable_declarator name: (identifier) @name value: [(arrow_function) (function_expression)]) @definition.function) @_top (#parent? @_top "program"))
((export_statement (lexical_declaration (variable_declarator name: (identifier) @name value: [(arrow_function) (function_expression)]) @definition.function)) @_top (#parent? @_top "program"))
; The declared result of a function held by a constant or a class property.
((lexical_declaration (variable_declarator value: [(arrow_function return_type: (type_annotation (_) @return.type)) (function_expression return_type: (type_annotation (_) @return.type))]) @return) @_top (#parent? @_top "program"))
((export_statement (lexical_declaration (variable_declarator value: [(arrow_function return_type: (type_annotation (_) @return.type)) (function_expression return_type: (type_annotation (_) @return.type))]) @return)) @_top (#parent? @_top "program"))
(public_field_definition name: [(property_identifier) (private_property_identifier)] value: [(arrow_function return_type: (type_annotation (_) @return.type)) (function_expression return_type: (type_annotation (_) @return.type))]) @return
(interface_declaration body: (interface_body (call_signature) @return.call))
(function_signature return_type: (type_annotation (_) @return.type)) @return
(method_signature name: (property_identifier) return_type: (type_annotation (_) @return.type)) @return
(abstract_method_signature name: (property_identifier) return_type: (type_annotation (_) @return.type)) @return
(class_declaration name: (type_identifier) @name) @definition.class
(abstract_class_declaration name: (type_identifier) @name) @definition.class
; `const Store = class extends Base {}` declares a class like any other.
(variable_declarator name: (identifier) @name value: (class)) @definition.class
(method_definition name: (property_identifier) @name) @definition.method
; ECMAScript private methods `#clone()` and their calls `this.#clone()`.
(method_definition name: (private_property_identifier) @name) @definition.method
(method_definition name: [(property_identifier) (private_property_identifier)] return_type: (type_annotation (_) @return.type)) @return
; `"~request"(...)` and its calls `this["~request"](...)`.
((method_definition name: (string . (string_fragment) @name .)) @definition.method (#match? @name "^[0-9A-Za-z_$~@-]+$"))
((method_signature name: (string . (string_fragment) @name .)) @definition.method (#match? @name "^[0-9A-Za-z_$~@-]+$"))
((abstract_method_signature name: (string . (string_fragment) @name .)) @definition.method (#match? @name "^[0-9A-Za-z_$~@-]+$"))
((method_definition name: (string . (string_fragment) @name .) return_type: (type_annotation (_) @return.type)) @return (#match? @name "^[0-9A-Za-z_$~@-]+$"))
((method_signature name: (string . (string_fragment) @name .) return_type: (type_annotation (_) @return.type)) @return (#match? @name "^[0-9A-Za-z_$~@-]+$"))
((abstract_method_signature name: (string . (string_fragment) @name .) return_type: (type_annotation (_) @return.type)) @return (#match? @name "^[0-9A-Za-z_$~@-]+$"))
((call_expression function: (subscript_expression object: (_) @qualifier index: (string . (string_fragment) @name .))) @reference.call (#match? @name "^[0-9A-Za-z_$~@-]+$"))
(method_signature name: (property_identifier) @name) @definition.method
(abstract_method_signature name: (property_identifier) @name) @definition.method
(interface_declaration name: (type_identifier) @name) @definition.interface
(type_alias_declaration name: (type_identifier) @name) @definition.type
(enum_declaration name: (identifier) @name) @definition.enum
(enum_body name: (property_identifier) @name @definition.constant)
(enum_assignment name: (property_identifier) @name) @definition.constant
; Fields of the class itself: `static readonly LIMIT = 5`.
(public_field_definition "static" name: (property_identifier) @name) @definition.variable
(public_field_definition "static" "readonly" name: (property_identifier) @name) @definition.constant
; `namespace Geometry { export function unit() }`: members resolve as `Geometry.unit`.
(internal_module name: (identifier) @name) @definition.module
(internal_module name: (nested_identifier) @name) @definition.module

(class_declaration (class_heritage (extends_clause value: (identifier) @name) @reference.inherit))
(variable_declarator value: (class (class_heritage (extends_clause value: (identifier) @name) @reference.inherit)))
(variable_declarator value: (class (class_heritage (extends_clause value: (member_expression object: (_) @qualifier property: (property_identifier) @name)) @reference.inherit)))
(variable_declarator value: (class (class_heritage (implements_clause (type_identifier) @name @reference.implementation))))
(variable_declarator value: (class (class_heritage (implements_clause (generic_type name: (type_identifier) @name) @reference.implementation))))
(class_declaration (class_heritage (extends_clause value: (member_expression object: (_) @qualifier property: (property_identifier) @name)) @reference.inherit))
(abstract_class_declaration (class_heritage (extends_clause value: (identifier) @name) @reference.inherit))
(abstract_class_declaration (class_heritage (extends_clause value: (member_expression object: (_) @qualifier property: (property_identifier) @name)) @reference.inherit))
(class_declaration (class_heritage (implements_clause (type_identifier) @name @reference.implementation)))
(class_declaration (class_heritage (implements_clause (generic_type name: (type_identifier) @name) @reference.implementation)))
(abstract_class_declaration (class_heritage (implements_clause (type_identifier) @name @reference.implementation)))
(abstract_class_declaration (class_heritage (implements_clause (generic_type name: (type_identifier) @name) @reference.implementation)))
(extends_type_clause (type_identifier) @name @reference.inherit)
(extends_type_clause (generic_type name: (type_identifier) @name) @reference.inherit)

(import_statement) @import.tree @import
(export_statement source: (string)) @import.tree @import
; `export { local as Name }` renames a declaration of this file.
(export_statement !source (export_clause)) @import.tree @import
(export_statement "default") @import.tree @import
(variable_declarator
  name: (identifier) @import.alias
  value: (call_expression function: (identifier) @_require arguments: (arguments . (string) @import.path))
  (#eq? @_require "require")) @import

; `await import("./page")` loads the module; the engine binds the names around it.
(call_expression function: (import) arguments: (arguments . (string) @import.path)) @import
(call_expression function: (identifier) @name) @reference.call
(call_expression function: (member_expression object: (_) @qualifier property: (property_identifier) @name)) @reference.call
(call_expression function: (member_expression object: (_) @qualifier property: (private_property_identifier) @name)) @reference.call
; The grammar reads `await api.get<User>()` as `(await api.get)<User>()`, likewise behind `!` and
; binary operators; the engine takes the last operand (`last_operand`).
(call_expression function: [(await_expression) (unary_expression) (binary_expression)] @name type_arguments: (_)) @reference.call
(new_expression constructor: (identifier) @name) @reference.call
(new_expression constructor: (member_expression object: (_) @qualifier property: (property_identifier) @name)) @reference.call
(type_identifier) @name @reference.type
(nested_type_identifier module: (_) @qualifier name: (type_identifier) @name) @reference.type

(required_parameter pattern: (identifier) @binding.name type: (type_annotation (_) @binding.type)) @binding
(optional_parameter pattern: (identifier) @binding.name type: (type_annotation (_) @binding.type)) @binding
(variable_declarator name: (identifier) @binding.name type: (type_annotation (_) @binding.type)) @binding
(variable_declarator name: (identifier) @binding.name value: (new_expression constructor: (_) @binding.ctor)) @binding
; `require(...)` binds an import, not a local of unknown type.
(variable_declarator name: (identifier) @binding.name value: (call_expression function: (_) @binding.call) (#not-eq? @binding.call "require")) @binding
; `const x = value as Name`: the cast declares x's type (the fast skim restricts the
; same way: a single identifier or predefined type after `as`).
(variable_declarator
  name: (identifier) @binding.name
  value: (as_expression (_) @_asserted . [(type_identifier) (predefined_type)] @binding.type)) @binding
; `const x = missing ? undefined : value as Name`: either that type or nothing.
(variable_declarator
  name: (identifier) @binding.name
  value: (ternary_expression
    consequence: [(undefined) (null)]
    alternative: (as_expression (_) @_asserted . [(type_identifier) (predefined_type)] @binding.type))) @binding
; The grammar nests the assertion in an unparenthesized await expression.
(variable_declarator
  name: (identifier) @binding.name
  value: (await_expression (as_expression (_) @_asserted . [(type_identifier) (predefined_type)] @binding.type))) @binding
(variable_declarator name: (identifier) @binding.name value: (await_expression (call_expression function: (_) @binding.call))) @binding
; A reassignment is another write of the variable: it keeps the receiver type from being proven.
(assignment_expression left: (identifier) @binding.name right: (identifier)) @binding
(assignment_expression left: (identifier) @binding.name right: (new_expression constructor: (_) @binding.ctor)) @binding
(assignment_expression left: (identifier) @binding.name right: (call_expression function: (_) @binding.call) (#not-eq? @binding.call "require")) @binding

; A lexical for-of target receives an array element, not the array's own type.
(for_in_statement kind: ["const" "let"] left: (identifier) @binding.name
  operator: "of" right: (identifier) @binding.range) @binding

(public_field_definition name: (property_identifier) @field.name type: (type_annotation (_) @field.type)) @field
(public_field_definition name: (private_property_identifier) @field.name type: (type_annotation (_) @field.type)) @field
(public_field_definition name: (property_identifier) @field.name value: (new_expression constructor: (_) @field.type)) @field
; A class property holding a function is callable: a method symbol (`this.name(...)`).
(public_field_definition
  name: [(property_identifier) (private_property_identifier)] @name
  value: [(arrow_function) (function_expression)]) @definition.method
(interface_declaration body: (interface_body (property_signature name: (property_identifier) @field.name) @field))
(interface_declaration body: (interface_body (property_signature name: (property_identifier) @field.name type: (type_annotation (_) @field.type)) @field))
(interface_declaration body: (interface_body (property_signature name: [(string) (number)] @field.name @field.literal) @field))
(interface_declaration body: (interface_body (property_signature name: [(string) (number)] @field.name @field.literal type: (type_annotation (_) @field.type)) @field))
(required_parameter [(accessibility_modifier) (override_modifier) "readonly"] pattern: (identifier) @field.name type: (type_annotation (_) @field.type)) @field
(assignment_expression
  left: (member_expression object: (this) property: (property_identifier) @field.name)
  right: (new_expression constructor: (_) @field.type)) @field

(member_expression
  object: (member_expression object: (identifier) @_process property: (property_identifier) @_env)
  property: (property_identifier) @env.name
  (#eq? @_process "process")
  (#eq? @_env "env")) @env
(subscript_expression
  object: (member_expression object: (identifier) @_process property: (property_identifier) @_env)
  index: (string) @env.name
  (#eq? @_process "process")
  (#eq? @_env "env")) @env

; Identifiers used as values in callback positions: arguments, literals, returns, assignments.
(arguments (identifier) @name @reference.value)
(arguments (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.value)
(pair value: (identifier) @name @reference.value)
(pair value: (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.value)
(shorthand_property_identifier) @name @reference.value
(return_statement (identifier) @name @reference.value)
(return_statement (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.value)
(variable_declarator value: (identifier) @name @reference.value)
(variable_declarator value: (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.value)
(assignment_expression right: (identifier) @name @reference.value)
(assignment_expression right: (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.value)
(export_statement (export_clause (export_specifier name: (identifier) @name @reference.value)))
(export_statement value: (identifier) @name @reference.value)
(export_statement value: (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.value)
; Any other identifier of an expression counts when it names an import or a declaration of the
; file (`names_value`, `module_values` in src/extract/lang/typescript.rs).
(identifier) @name @reference.name
; A parenthesized expression statement only comes from Svelte markup (`onclick={save}`,
; `{$user.name}`, src/extract/sfc.rs): the identifier or member object is used as a value.
(expression_statement (parenthesized_expression (identifier) @name @reference.value))
(expression_statement
  (parenthesized_expression (member_expression object: (identifier) @name) @reference.value))

; Parameters and function locals shadow module names (`onResponse?.(x)` calls the parameter).
(catch_clause parameter: (identifier) @local)
(for_in_statement kind: ["const" "let"] left: (identifier) @local)
(function_expression name: (identifier) @local)
(generator_function name: (identifier) @local)
(required_parameter pattern: (identifier) @local)
(optional_parameter pattern: (identifier) @local)
(arrow_function parameter: (identifier) @local)
((lexical_declaration (variable_declarator name: (identifier) @local)) @_top (#parent? @_top "statement_block"))
((variable_declaration (variable_declarator name: (identifier) @local)) @_top (#parent? @_top "statement_block"))
; `cb: (error: Error) => void` names a parameter of the type, which hides nothing. The parameters
; of a method signature belong to the method, which has a symbol of its own.
[
  (function_type parameters: (formal_parameters) @type.parameters)
  (constructor_type parameters: (formal_parameters) @type.parameters)
  (call_signature parameters: (formal_parameters) @type.parameters)
  (construct_signature parameters: (formal_parameters) @type.parameters)
]
; Destructured parameters and locals (`({text, onResponse}) => ...`, `const [a, b] = ...`).
(object_pattern (shorthand_property_identifier_pattern) @local)
(object_pattern (pair_pattern value: (identifier) @local))
(object_pattern (object_assignment_pattern left: (shorthand_property_identifier_pattern) @local))
(array_pattern (identifier) @local)

; Functions in an object literal bound at module level (`export const actions = { save: async () => ... }`).
((pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method (#parent? @definition.method "object" "variable_declarator" "lexical_declaration" "program"))
((pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method (#parent? @definition.method "object" "variable_declarator" "lexical_declaration" "export_statement"))
((pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method (#parent? @definition.method "object" "export_statement"))

; Untyped parameters of callbacks passed to a call: linked to the callee's declared
; callback signature by argument and parameter index in the engine post-pass (TASK 263).
(call_expression
  function: [(identifier) (member_expression)] @cb.callee
  arguments: (arguments [(arrow_function) (function_expression) (generator_function)] @cb.fn))
; `const run: Handler = (context) => ...`: the annotation types the parameters of the value.
[
  (variable_declarator
    type: (type_annotation [(type_identifier) @cb.callee (generic_type name: (type_identifier) @cb.callee) (function_type) @cb.callee])
    value: [
      (arrow_function) @cb.fn
      (function_expression) @cb.fn
      (ternary_expression consequence: [(arrow_function) (function_expression)] @cb.fn)
      (ternary_expression alternative: [(arrow_function) (function_expression)] @cb.fn)
    ])
  (public_field_definition
    type: (type_annotation [(type_identifier) @cb.callee (generic_type name: (type_identifier) @cb.callee) (function_type) @cb.callee])
    value: [(arrow_function) (function_expression)] @cb.fn)
]
; A callback supplied in an options object owns a body, not a global binding.
(call_expression arguments: (arguments (object
  (pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.option)))
; Only direct returns of a function whose annotated result is or names a function type.
[
  (arrow_function return_type: (type_annotation [(type_identifier) @cb.callee (generic_type name: (type_identifier) @cb.callee) (function_type) @cb.callee])
    body: [
      (statement_block (return_statement [(arrow_function) (function_expression)] @cb.fn))
      (arrow_function) @cb.fn
      (function_expression) @cb.fn
    ])
  (function_declaration return_type: (type_annotation [(type_identifier) @cb.callee (generic_type name: (type_identifier) @cb.callee) (function_type) @cb.callee])
    body: (statement_block (return_statement [(arrow_function) (function_expression)] @cb.fn)))
  (function_expression return_type: (type_annotation [(type_identifier) @cb.callee (generic_type name: (type_identifier) @cb.callee) (function_type) @cb.callee])
    body: (statement_block (return_statement [(arrow_function) (function_expression)] @cb.fn)))
  (method_definition return_type: (type_annotation [(type_identifier) @cb.callee (generic_type name: (type_identifier) @cb.callee) (function_type) @cb.callee])
    body: (statement_block (return_statement [(arrow_function) (function_expression)] @cb.fn)))
]
