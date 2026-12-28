; C++ facts for the extraction engine (src/extract/engine.rs capture convention); also CUDA and
; Metal sources. Declarations without body get the declaration flag (src/extract/lang/c.rs);
; out-of-line definitions `T Type::name(...)` name their owner.

(function_definition declarator: (function_declarator declarator: (operator_name) @name)) @definition.function
(function_definition declarator: (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (operator_name) @name))) @definition.function
(function_definition declarator: (function_declarator declarator: (qualified_identifier name: (qualified_identifier scope: (_) @owner name: (operator_name) @name)))) @definition.function
(function_definition declarator: (reference_declarator (function_declarator declarator: (operator_name) @name))) @definition.function
(function_definition declarator: (reference_declarator (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (operator_name) @name)))) @definition.function
(function_definition declarator: (reference_declarator (function_declarator declarator: (qualified_identifier name: (qualified_identifier scope: (_) @owner name: (operator_name) @name))))) @definition.function
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (operator_name) @name))) @definition.function
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (operator_name) @name)))) @definition.function
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (qualified_identifier name: (qualified_identifier scope: (_) @owner name: (operator_name) @name))))) @definition.function
(field_declaration declarator: (function_declarator declarator: (operator_name) @name)) @definition.method
(field_declaration declarator: (reference_declarator (function_declarator declarator: (operator_name) @name))) @definition.method
(field_declaration declarator: (pointer_declarator declarator: (function_declarator declarator: (operator_name) @name))) @definition.method
(declaration declarator: (function_declarator declarator: (operator_name) @name)) @definition.function
(declaration declarator: (reference_declarator (function_declarator declarator: (operator_name) @name))) @definition.function
(declaration declarator: (pointer_declarator declarator: (function_declarator declarator: (operator_name) @name))) @definition.function
(declaration declarator: (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (operator_name) @name))) @definition.function
(function_definition
  declarator: (function_declarator
    declarator: (qualified_identifier
      scope: (_) @owner
      name: (qualified_identifier name: (identifier) @name)))) @definition.function
(function_definition
  declarator: (reference_declarator
    (function_declarator
      declarator: (qualified_identifier
        scope: (_) @owner
        name: (qualified_identifier name: (identifier) @name))))) @definition.function
(function_definition
  declarator: (pointer_declarator
    (function_declarator
      declarator: (qualified_identifier
        scope: (_) @owner
        name: (qualified_identifier name: (identifier) @name))))) @definition.function
(function_definition declarator: (function_declarator declarator: (identifier) @name)) @definition.function
(function_definition declarator: (function_declarator declarator: (parenthesized_declarator (identifier) @name))) @definition.function
(function_definition declarator: (function_declarator declarator: (field_identifier) @name)) @definition.function
(function_definition declarator: (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (identifier) @name))) @definition.function
; Out-of-line destructor definitions keep their class scope (`Iterator::~Iterator`).
(function_definition declarator: (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (destructor_name) @name))) @definition.function
; Any pointer/reference depth; the engine unwraps the captured chain to the function name and
; owner.
(function_definition declarator: (pointer_declarator) @name) @definition.function
(function_definition declarator: (reference_declarator) @name) @definition.function
; GoogleTest/Catch2 fixture macros: the first parameter names the fixture class whose methods
; the test body calls unqualified (`TEST_F(Fixture, Name) { Method(); }`).
((function_definition
  declarator: (function_declarator
    declarator: (identifier) @name
    parameters: (parameter_list . (parameter_declaration type: (type_identifier) @owner))))
  @definition.function
  (#any-of? @name "TEST_F" "TEST_P" "TYPED_TEST" "TYPED_TEST_P" "TEST_CASE_METHOD"))
; Function declarations anywhere (prototypes inside bodies are rare); file-level variables at
; file level, in include guards and in namespaces or `extern "C"`.
(declaration declarator: (function_declarator declarator: (identifier) @name)) @definition.function
(declaration declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @name))) @definition.function
(declaration declarator: (reference_declarator (function_declarator declarator: (identifier) @name))) @definition.function
(declaration declarator: (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (identifier) @name))) @definition.function
(declaration declarator: (pointer_declarator declarator: (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (identifier) @name)))) @definition.function
(declaration declarator: (reference_declarator (function_declarator declarator: (qualified_identifier scope: (_) @owner name: (identifier) @name)))) @definition.function
; Nested pointer/reference declarations: the engine keeps only chains reaching a function.
(declaration declarator: (pointer_declarator declarator: [(pointer_declarator) (reference_declarator)] @name)) @definition.function
(declaration declarator: (reference_declarator [(pointer_declarator) (reference_declarator)] @name)) @definition.function
(field_declaration declarator: (function_declarator declarator: (field_identifier) @name)) @definition.method
(field_declaration declarator: (pointer_declarator declarator: (function_declarator declarator: (field_identifier) @name))) @definition.method
(field_declaration declarator: (reference_declarator (function_declarator declarator: (field_identifier) @name))) @definition.method
(field_declaration declarator: (pointer_declarator declarator: [(pointer_declarator) (reference_declarator)] @name)) @definition.method
(field_declaration declarator: (reference_declarator [(pointer_declarator) (reference_declarator)] @name)) @definition.method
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
; Data members of the class itself: `static constexpr int limit = 5`.
((field_declaration (storage_class_specifier) @_static declarator: (field_identifier) @name) @definition.variable (#eq? @_static "static"))
((field_declaration (storage_class_specifier) @_static declarator: (pointer_declarator declarator: (field_identifier) @name)) @definition.variable (#eq? @_static "static"))
((field_declaration (storage_class_specifier) @_static declarator: (array_declarator declarator: (field_identifier) @name)) @definition.variable (#eq? @_static "static"))
((field_declaration (storage_class_specifier) @_static (type_qualifier) @_const declarator: (field_identifier) @name) @definition.constant (#eq? @_static "static") (#match? @_const "^const"))
((field_declaration (storage_class_specifier) @_static (type_qualifier) @_const declarator: (pointer_declarator declarator: (field_identifier) @name)) @definition.constant (#eq? @_static "static") (#match? @_const "^const"))
((field_declaration (storage_class_specifier) @_static (type_qualifier) @_const declarator: (array_declarator declarator: (field_identifier) @name)) @definition.constant (#eq? @_static "static") (#match? @_const "^const"))
(namespace_definition name: (namespace_identifier) @name) @definition.module
(type_definition declarator: (type_identifier) @name) @definition.type
(type_definition declarator: (pointer_declarator declarator: (type_identifier) @name)) @definition.type
(type_definition declarator: (reference_declarator (type_identifier) @name)) @definition.type
(type_definition declarator: (pointer_declarator declarator: [(pointer_declarator) (reference_declarator)] @name)) @definition.type
(type_definition declarator: (reference_declarator [(pointer_declarator) (reference_declarator)] @name)) @definition.type
(alias_declaration name: (type_identifier) @name) @definition.type
(preproc_def name: (identifier) @name) @definition.macro
(preproc_function_def name: (identifier) @name) @definition.macro
((declaration declarator: (init_declarator declarator: (identifier) @name)) @_top @definition.variable (#parent? @_top "translation_unit"))
((preproc_ifdef (declaration declarator: (init_declarator declarator: (identifier) @name)) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_if (declaration declarator: (init_declarator declarator: (identifier) @name)) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_else (declaration declarator: (init_declarator declarator: (identifier) @name)) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_elif (declaration declarator: (init_declarator declarator: (identifier) @name)) @definition.variable) (#outside? @definition.variable "compound_statement"))
(declaration_list (declaration declarator: (init_declarator declarator: (identifier) @name)) @definition.variable)

; Lua-style `API int (name) (...)` declarations.
(declaration declarator: (function_declarator declarator: (parenthesized_declarator (identifier) @name))) @definition.function
(declaration declarator: (pointer_declarator declarator: (function_declarator declarator: (parenthesized_declarator (identifier) @name)))) @definition.function

; File-level tables (`static const Reg funcs[] = {...}`): their entries are references.
((declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @_top @definition.variable (#parent? @_top "translation_unit"))
((declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @_top @definition.variable (#parent? @_top "translation_unit"))
((preproc_ifdef (declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_if (declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_else (declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_elif (declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_ifdef (declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_if (declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_else (declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_elif (declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @definition.variable) (#outside? @definition.variable "compound_statement"))
(declaration_list (declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @definition.variable)
(declaration_list (declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @definition.variable)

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
(call_expression function: (template_function name: (identifier) @name)) @reference.call
(call_expression function: (qualified_identifier scope: (_) @qualifier name: (template_function name: (identifier) @name))) @reference.call
(new_expression type: (type_identifier) @name) @reference.call
(new_expression type: (qualified_identifier scope: (_) @qualifier name: (type_identifier) @name)) @reference.call
(type_identifier) @name @reference.type
(qualified_identifier scope: (namespace_identifier) @qualifier name: (type_identifier) @name) @reference.type

(parameter_declaration type: (_) @binding.type declarator: (identifier) @binding.name) @binding
(parameter_declaration type: (_) @binding.type declarator: (pointer_declarator declarator: (identifier) @binding.name)) @binding
(parameter_declaration type: (_) @binding.type declarator: (reference_declarator (identifier) @binding.name)) @binding
(parameter_declaration type: (_) @binding.type declarator: (pointer_declarator declarator: [(pointer_declarator) (reference_declarator)] @binding.name)) @binding
(parameter_declaration type: (_) @binding.type declarator: (reference_declarator [(pointer_declarator) (reference_declarator)] @binding.name)) @binding
(declaration type: (_) @binding.type declarator: (identifier) @binding.name (#not-eq? @binding.type "auto")) @binding
(declaration type: (_) @binding.type declarator: (pointer_declarator declarator: (identifier) @binding.name) (#not-eq? @binding.type "auto")) @binding
(declaration type: (_) @binding.type declarator: (reference_declarator (identifier) @binding.name) (#not-eq? @binding.type "auto")) @binding
(declaration type: (_) @binding.type declarator: (pointer_declarator declarator: [(pointer_declarator) (reference_declarator)] @binding.name) (#not-eq? @binding.type "auto")) @binding
(declaration type: (_) @binding.type declarator: (reference_declarator [(pointer_declarator) (reference_declarator)] @binding.name) (#not-eq? @binding.type "auto")) @binding
(declaration type: (_) @binding.type declarator: (init_declarator declarator: (identifier) @binding.name) (#not-eq? @binding.type "auto")) @binding
(declaration
  type: (_) @binding.type
  declarator: (init_declarator declarator: (pointer_declarator declarator: (identifier) @binding.name))
  (#not-eq? @binding.type "auto")) @binding
(declaration
  type: (_) @binding.type
  declarator: (init_declarator declarator: (reference_declarator (identifier) @binding.name))
  (#not-eq? @binding.type "auto")) @binding
(declaration
  type: (_) @binding.type
  declarator: (init_declarator declarator: (pointer_declarator declarator: [(pointer_declarator) (reference_declarator)] @binding.name))
  (#not-eq? @binding.type "auto")) @binding
(declaration
  type: (_) @binding.type
  declarator: (init_declarator declarator: (reference_declarator [(pointer_declarator) (reference_declarator)] @binding.name))
  (#not-eq? @binding.type "auto")) @binding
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

(field_declaration type: (_) @field.type declarator: (field_identifier) @field.name) @field
(field_declaration type: (_) @field.type declarator: (pointer_declarator declarator: (field_identifier) @field.name)) @field
(field_declaration type: (_) @field.type declarator: (array_declarator declarator: (field_identifier) @field.name)) @field
(field_declaration type: (_) @field.type declarator: (pointer_declarator declarator: [(pointer_declarator) (reference_declarator)] @field.name)) @field
(field_declaration type: (_) @field.type declarator: (reference_declarator [(pointer_declarator) (reference_declarator)] @field.name)) @field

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
