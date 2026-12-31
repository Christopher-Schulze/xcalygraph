; C++ facts for the extraction engine (src/extract/engine.rs capture convention); also CUDA and
; Metal sources. Declarations without body get the declaration flag (src/extract/lang/c.rs);
; out-of-line definitions `T Type::name(...)` name their owner.

; Everything that a declarator names, at any depth of stars and brackets: functions, prototypes,
; variables outside of functions, members and types. `declared_kind` in the engine tells which.
(function_definition declarator: (_) @name) @definition.declarator
(declaration declarator: (_) @name) @definition.declarator
(type_definition declarator: (_) @name) @definition.declarator
(field_declaration declarator: (_) @name) @definition.declarator
; GoogleTest/Catch2 fixture macros: the first parameter names the fixture class whose methods
; the test body calls unqualified (`TEST_F(Fixture, Name) { Method(); }`).
((function_definition
  declarator: (function_declarator
    declarator: (identifier) @name
    parameters: (parameter_list . (parameter_declaration type: (type_identifier) @owner))))
  @definition.function
  (#any-of? @name "TEST_F" "TEST_P" "TYPED_TEST" "TYPED_TEST_P" "TEST_CASE_METHOD"))
(function_definition type: (type_identifier) @return.type) @return
(function_definition type: (qualified_identifier name: (type_identifier) @return.type)) @return
(class_specifier name: (type_identifier) @name body: (_)) @definition.class
(class_specifier name: (qualified_identifier scope: (_) @owner name: (type_identifier) @name) body: (_)) @definition.class
(struct_specifier name: (type_identifier) @name body: (_)) @definition.struct
(struct_specifier name: (qualified_identifier scope: (_) @owner name: (type_identifier) @name) body: (_)) @definition.struct
(union_specifier name: (type_identifier) @name body: (_)) @definition.struct
(union_specifier name: (qualified_identifier scope: (_) @owner name: (type_identifier) @name) body: (_)) @definition.struct
(enum_specifier name: (type_identifier) @name body: (_)) @definition.enum
(enum_specifier name: (qualified_identifier scope: (_) @owner name: (type_identifier) @name) body: (_)) @definition.enum
(enumerator name: (identifier) @name) @definition.constant
(namespace_definition name: (namespace_identifier) @name) @definition.module
(alias_declaration name: (type_identifier) @name) @definition.type
(preproc_def name: (identifier) @name) @definition.macro
(preproc_function_def name: (identifier) @name) @definition.macro

(preproc_include path: (_) @import.tree) @import

(base_class_clause (type_identifier) @name) @reference.inherit
(base_class_clause (template_type name: (type_identifier) @name)) @reference.inherit
(base_class_clause (qualified_identifier scope: (_) @qualifier name: (type_identifier) @name)) @reference.inherit

; Value declarations with a user type construct a temporary/default object (`Slice key;`,
; `Writer w(&mutex_)`); pointer and reference declarators are not constructor calls.
(declaration type: (type_identifier) @name declarator: (identifier)) @reference.call
(declaration
  type: (type_identifier) @name
  declarator: (init_declarator
    declarator: (identifier)
    value: (argument_list))) @reference.call
(declaration
  type: (type_identifier) @name
  declarator: (init_declarator
    declarator: (identifier)
    value: (identifier))) @reference.call
(declaration
  type: (qualified_identifier scope: (_) @qualifier name: (type_identifier) @name)
  declarator: (identifier)) @reference.call
(declaration
  type: (qualified_identifier scope: (_) @qualifier name: (type_identifier) @name)
  declarator: (init_declarator
    declarator: (identifier)
    value: [(argument_list) (identifier)])) @reference.call
; Returning an lvalue of a class type copies it (`return s;`): the call target is the
; enclosing function's return type, resolved by the resolver.
(return_statement
  [(identifier) (field_expression) (subscript_expression) (pointer_expression)] @return.value) @return.construct
(call_expression function: (identifier) @name) @reference.call
(call_expression function: (qualified_identifier scope: (_) @qualifier name: (identifier) @name)) @reference.call
; `std::chrono::now()`, `a::b::C::make<T>()`: the engine joins the scopes.
(call_expression function: (qualified_identifier name: (qualified_identifier scope: (_) @qualifier name: [(identifier) @name (template_function name: (identifier) @name)]))) @reference.call
(call_expression function: (qualified_identifier name: (qualified_identifier name: (qualified_identifier scope: (_) @qualifier name: [(identifier) @name (template_function name: (identifier) @name)])))) @reference.call
(call_expression function: (qualified_identifier name: (qualified_identifier name: (qualified_identifier name: (qualified_identifier scope: (_) @qualifier name: [(identifier) @name (template_function name: (identifier) @name)]))))) @reference.call
(call_expression function: (field_expression argument: (_) @qualifier field: (field_identifier) @name)) @reference.call
; `row.value<int>()`
(call_expression function: (field_expression argument: (_) @qualifier field: (template_method name: (field_identifier) @name))) @reference.call
(call_expression function: (template_function name: (identifier) @name)) @reference.call
(call_expression function: (qualified_identifier scope: (_) @qualifier name: (template_function name: (identifier) @name))) @reference.call
(new_expression type: (type_identifier) @name) @reference.call
(new_expression type: (qualified_identifier scope: (_) @qualifier name: (type_identifier) @name)) @reference.call
(type_identifier) @name @reference.type
(qualified_identifier scope: (namespace_identifier) @qualifier name: (type_identifier) @name) @reference.type

; Names with their type at any depth of stars and brackets.
(parameter_declaration type: (_) @binding.type declarator: (_) @binding.name) @binding
(declaration type: (_) @binding.type declarator: (_) @binding.name (#not-eq? @binding.type "auto")) @binding
(optional_parameter_declaration type: (_) @binding.type declarator: (_) @binding.name) @binding
(for_range_loop type: (_) @binding.type declarator: (_) @binding.name (#not-eq? @binding.type "auto")) @binding
(declaration
  type: (placeholder_type_specifier)
  declarator: (init_declarator
    declarator: (identifier) @binding.name
    value: (call_expression function: (identifier) @binding.ctor))
  (#match? @binding.ctor "^[A-Z]")) @binding
(declaration
  type: (placeholder_type_specifier)
  declarator: (init_declarator
    declarator: (pointer_declarator declarator: (identifier) @binding.name)
    value: (new_expression type: (_) @binding.type))) @binding
(declaration
  type: (placeholder_type_specifier)
  declarator: (init_declarator
    declarator: (identifier) @binding.name
    value: (new_expression type: (_) @binding.type))) @binding

(field_declaration type: (_) @field.type declarator: (_) @field.name) @field

(call_expression
  function: [(identifier) (qualified_identifier)] @_getenv
  arguments: (argument_list . (string_literal) @env.name)
  (#any-of? @_getenv "getenv" "std::getenv" "secure_getenv")) @env

; Identifiers used as values: arguments, returns, initializers, comparisons, cases.
(argument_list (identifier) @name @reference.value)
(return_statement (identifier) @name @reference.value)
(init_declarator value: (identifier) @name @reference.value)
(initializer_list (identifier) @name @reference.value)
(initializer_pair value: (identifier) @name @reference.value)
(binary_expression [left: (identifier) right: (identifier)] @name @reference.value)
(case_statement value: (identifier) @name @reference.value)
(argument_list (qualified_identifier scope: (_) @qualifier name: (identifier) @name) @reference.value)
(argument_list (pointer_expression argument: (identifier) @name) @reference.value)
(initializer_list (pointer_expression argument: (identifier) @name) @reference.value)
(initializer_pair value: (pointer_expression argument: (identifier) @name) @reference.value)
(argument_list (pointer_expression argument: (qualified_identifier scope: (_) @qualifier name: (identifier) @name)) @reference.value)
(assignment_expression right: (identifier) @name @reference.value)
(assignment_expression right: (pointer_expression argument: (identifier) @name) @reference.value)
(conditional_expression consequence: (identifier) @name @reference.value)
(conditional_expression alternative: (identifier) @name @reference.value)
(assignment_expression right: (pointer_expression argument: (qualified_identifier scope: (_) @qualifier name: (identifier) @name)) @reference.value)
