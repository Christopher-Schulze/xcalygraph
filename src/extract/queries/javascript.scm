; JavaScript facts for the extraction engine (src/extract/engine.rs capture convention).

((lexical_declaration (variable_declarator name: (identifier) @name) @definition.constant) @_top (#parent? @_top "program"))
((export_statement (lexical_declaration (variable_declarator name: (identifier) @name) @definition.constant)) @_top (#parent? @_top "program"))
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
(generator_function_declaration name: (identifier) @name) @definition.function
((lexical_declaration (variable_declarator name: (identifier) @name value: [(arrow_function) (function_expression)]) @definition.function) @_top (#parent? @_top "program"))
((export_statement (lexical_declaration (variable_declarator name: (identifier) @name value: [(arrow_function) (function_expression)]) @definition.function)) @_top (#parent? @_top "program"))
((variable_declaration (variable_declarator name: (identifier) @name value: [(arrow_function) (function_expression)]) @definition.function) @_top (#parent? @_top "program"))
((export_statement (variable_declaration (variable_declarator name: (identifier) @name value: [(arrow_function) (function_expression)]) @definition.function)) @_top (#parent? @_top "program"))
(class_declaration name: (identifier) @name) @definition.class
; `const Store = class extends Base {}` declares a class like any other.
(variable_declarator name: (identifier) @name value: (class)) @definition.class
; `module.exports = class Store {}`, `module.exports = class {}` and `exports.Store = class {}`.
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_module property: (property_identifier) @_exports)
  right: (class name: (identifier) @name) @definition.class)) @_top
  (#eq? @_module "module") (#eq? @_exports "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_module property: (property_identifier) @name)
  right: (class !name) @definition.class)) @_top
  (#eq? @_module "module") (#eq? @name "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_exports property: (property_identifier) @name)
  right: (class)) @definition.class) @_top
  (#eq? @_exports "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression
    object: (member_expression object: (identifier) @_module property: (property_identifier) @_exports)
    property: (property_identifier) @name)
  right: (class)) @definition.class) @_top
  (#eq? @_module "module") (#eq? @_exports "exports") (#parent? @_top "program"))
; The name of an exported function expression is private to its body.
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_module property: (property_identifier) @_exports)
  right: (function_expression name: (identifier) @name) @definition.function)) @_top
  (#eq? @_module "module") (#eq? @_exports "exports") (#parent? @_top "program"))
; CommonJS and object-member functions: `exports.f = function`, `module.exports.f = ...`,
; `app.handle = function handle()`; `Type.prototype.m = function` is a method of `Type`.
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_exports property: (property_identifier) @name)
  right: [(function_expression) (arrow_function)]) @definition.function) @_top
  (#eq? @_exports "exports") (#parent? @_top "program"))
; `app.render = function`: a method of the object, not a bare name of the module.
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @owner property: (property_identifier) @name)
  right: [(function_expression) (arrow_function)]) @definition.method) @_top
  (#not-eq? @owner "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression
    object: (member_expression object: (identifier) @_module property: (property_identifier) @_exports)
    property: (property_identifier) @name)
  right: [(function_expression) (arrow_function)]) @definition.function) @_top
  (#eq? @_module "module")
  (#eq? @_exports "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression
    object: (member_expression object: (identifier) @owner property: (property_identifier) @_prototype)
    property: (property_identifier) @name)
  right: [(function_expression) (arrow_function)]) @definition.method) @_top
  (#eq? @_prototype "prototype") (#parent? @_top "program"))
(method_definition name: (property_identifier) @name) @definition.method
; `"~request"(...)` and its calls `this["~request"](...)`.
((method_definition name: (string . (string_fragment) @name .)) @definition.method (#match? @name "^[0-9A-Za-z_$~@-]+$"))
((call_expression function: (subscript_expression object: (_) @qualifier index: (string . (string_fragment) @name .))) @reference.call (#match? @name "^[0-9A-Za-z_$~@-]+$"))
; ECMAScript private methods `#clone()` and their calls `this.#clone()`.
(method_definition name: (private_property_identifier) @name) @definition.method

(class_declaration (class_heritage (identifier) @name @reference.inherit))
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_module property: (property_identifier) @_exports)
  right: (class (class_heritage (identifier) @name @reference.inherit)))) @_top
  (#eq? @_module "module") (#eq? @_exports "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_exports)
  right: (class (class_heritage (identifier) @name @reference.inherit)))) @_top
  (#eq? @_exports "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression
    object: (member_expression object: (identifier) @_module property: (property_identifier) @_exports))
  right: (class (class_heritage (identifier) @name @reference.inherit)))) @_top
  (#eq? @_module "module") (#eq? @_exports "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_module property: (property_identifier) @_exports)
  right: (class (class_heritage (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.inherit)))) @_top
  (#eq? @_module "module") (#eq? @_exports "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression object: (identifier) @_exports)
  right: (class (class_heritage (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.inherit)))) @_top
  (#eq? @_exports "exports") (#parent? @_top "program"))
((expression_statement (assignment_expression
  left: (member_expression
    object: (member_expression object: (identifier) @_module property: (property_identifier) @_exports))
  right: (class (class_heritage (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.inherit)))) @_top
  (#eq? @_module "module") (#eq? @_exports "exports") (#parent? @_top "program"))
(variable_declarator value: (class (class_heritage (identifier) @name @reference.inherit)))
(variable_declarator value: (class (class_heritage (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.inherit)))
(class_declaration (class_heritage (member_expression object: (_) @qualifier property: (property_identifier) @name) @reference.inherit))

(import_statement) @import.tree @import
(export_statement source: (string)) @import.tree @import
; `export { local as Name }` renames a declaration of this file.
(export_statement !source (export_clause)) @import.tree @import
(export_statement "default") @import.tree @import
(variable_declarator
  name: (identifier) @import.alias
  value: (call_expression function: (identifier) @_require arguments: (arguments . (string) @import.path))
  (#eq? @_require "require")) @import
; `var compileETag = require('./utils').compileETag`: one member of a required module.
(variable_declarator
  name: (identifier) @import.alias
  value: (member_expression
    object: (call_expression function: (identifier) @_require arguments: (arguments . (string) @import.path))
    property: (property_identifier) @import.name)
  (#eq? @_require "require")) @import

; `await import("./page")` loads the module; the engine binds the names around it.
(call_expression function: (import) arguments: (arguments . (string) @import.path)) @import
(call_expression function: (identifier) @name) @reference.call
(call_expression function: (member_expression object: (_) @qualifier property: (property_identifier) @name)) @reference.call
(call_expression function: (member_expression object: (_) @qualifier property: (private_property_identifier) @name)) @reference.call
(new_expression constructor: (identifier) @name) @reference.call
(new_expression constructor: (member_expression object: (_) @qualifier property: (property_identifier) @name)) @reference.call

(variable_declarator name: (identifier) @binding.name value: (new_expression constructor: (_) @binding.ctor)) @binding
; `require(...)` binds an import, not a local of unknown type.
(variable_declarator name: (identifier) @binding.name value: (call_expression function: (_) @binding.call) (#not-eq? @binding.call "require")) @binding
(variable_declarator name: (identifier) @binding.name value: (await_expression (call_expression function: (_) @binding.call))) @binding
; A reassignment is another write of the variable: it keeps the receiver type from being proven.
(assignment_expression left: (identifier) @binding.name right: (identifier)) @binding
(assignment_expression left: (identifier) @binding.name right: (new_expression constructor: (_) @binding.ctor)) @binding
(assignment_expression left: (identifier) @binding.name right: (call_expression function: (_) @binding.call) (#not-eq? @binding.call "require")) @binding

; A lexical for-of target receives an array element, not the array's own type.
(for_in_statement kind: ["const" "let"] left: (identifier) @binding.name
  operator: "of" right: (identifier) @binding.range) @binding

(assignment_expression
  left: (member_expression object: (this) property: (property_identifier) @field.name)
  right: (new_expression constructor: (_) @field.type)) @field
; Fields of the class itself: `static limit = 5`.
(field_definition "static" property: (property_identifier) @name) @definition.variable
(field_definition property: (property_identifier) @field.name value: (new_expression constructor: (_) @field.type)) @field
; A class property holding a function is callable: a method symbol (`this.name(...)`).
(field_definition
  property: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition.method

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
(formal_parameters (identifier) @local)
(formal_parameters (assignment_pattern left: (identifier) @local))
(arrow_function parameter: (identifier) @local)
((lexical_declaration (variable_declarator name: (identifier) @local)) @_top (#parent? @_top "statement_block"))
((variable_declaration (variable_declarator name: (identifier) @local)) @_top (#parent? @_top "statement_block"))
; Destructured parameters and locals (`({text, onResponse}) => ...`, `const [a, b] = ...`).
(object_pattern (shorthand_property_identifier_pattern) @local)
(object_pattern (pair_pattern value: (identifier) @local))
(object_pattern (object_assignment_pattern left: (shorthand_property_identifier_pattern) @local))
(array_pattern (identifier) @local)

; Functions in an object literal bound at module level (`export const actions = { save: async () => ... }`).
((pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method (#parent? @definition.method "object" "variable_declarator" "lexical_declaration" "program"))
((pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method (#parent? @definition.method "object" "variable_declarator" "lexical_declaration" "export_statement"))
((pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method (#parent? @definition.method "object" "variable_declarator" "variable_declaration" "program"))
((pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method (#parent? @definition.method "object" "export_statement"))
; `module.exports = { run: function () {} }`.
(assignment_expression
  left: (member_expression object: (identifier) @_module property: (property_identifier) @_exports)
  right: (object (pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method)
  (#eq? @_module "module") (#eq? @_exports "exports"))
; `Type.prototype = { run() {} }`, `Object.assign(Type.prototype, { run() {} })`.
(assignment_expression
  left: (member_expression object: (identifier) @owner property: (property_identifier) @_prototype)
  right: (object [
    (pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method
    (method_definition name: (property_identifier) @name) @definition.method])
  (#eq? @_prototype "prototype"))
(call_expression
  arguments: (arguments
    (member_expression object: (identifier) @owner property: (property_identifier) @_prototype)
    (object [
      (pair key: (property_identifier) @name value: [(arrow_function) (function_expression)]) @definition.method
      (method_definition name: (property_identifier) @name) @definition.method]))
  (#eq? @_prototype "prototype"))

; Untyped parameters of callbacks passed to a call: linked to the callee's declared
; callback signature by argument and parameter index in the engine post-pass (TASK 263).
(call_expression
  function: [(identifier) (member_expression)] @cb.callee
  arguments: (arguments [(arrow_function) (function_expression) (generator_function)] @cb.fn))
