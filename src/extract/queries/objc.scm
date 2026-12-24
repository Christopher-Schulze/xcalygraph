; Objective-C facts for the extraction engine (src/extract/engine.rs capture convention): the C
; patterns (the grammar extends C) plus classes, protocols, methods and messages. Methods are
; named by their first selector part.

(function_definition declarator: (function_declarator declarator: (identifier) @name)) @definition.function
(function_definition declarator: (function_declarator declarator: (parenthesized_declarator (identifier) @name))) @definition.function
; Any pointer depth, including a star before a parenthesized core; the engine unwraps the chain.
(function_definition declarator: (pointer_declarator) @name) @definition.function
; Function declarations anywhere (prototypes inside bodies are rare); file-level variables at
; file level, in include guards and in namespaces or `extern "C"`.
(declaration declarator: (function_declarator declarator: (identifier) @name)) @definition.function
(declaration declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @name))) @definition.function
; Nested pointers: the engine keeps only declarations whose chain reaches a function declarator.
(declaration declarator: (pointer_declarator declarator: (pointer_declarator) @name)) @definition.function
(function_definition type: (type_identifier) @return.type) @return
(function_definition type: (struct_specifier name: (type_identifier) @return.type)) @return
(struct_specifier name: (type_identifier) @name body: (_)) @definition.struct
(union_specifier name: (type_identifier) @name body: (_)) @definition.struct
(enum_specifier name: (type_identifier) @name body: (_)) @definition.enum
(enumerator name: (identifier) @name) @definition.constant
(type_definition declarator: (type_identifier) @name) @definition.type
(type_definition declarator: (pointer_declarator declarator: (type_identifier) @name)) @definition.type
(type_definition declarator: (pointer_declarator declarator: (pointer_declarator) @name)) @definition.type
(preproc_def name: (identifier) @name) @definition.macro
(preproc_function_def name: (identifier) @name) @definition.macro
((declaration declarator: (init_declarator declarator: (identifier) @name)) @_top @definition.variable (#parent? @_top "translation_unit"))
((preproc_ifdef (declaration declarator: (init_declarator declarator: (identifier) @name)) @definition.variable) (#outside? @definition.variable "compound_statement"))
(declaration_list (declaration declarator: (init_declarator declarator: (identifier) @name)) @definition.variable)
((declaration declarator: (identifier) @name) @_top @definition.variable (#parent? @_top "translation_unit"))
((preproc_ifdef (declaration declarator: (identifier) @name) @definition.variable) (#outside? @definition.variable "compound_statement"))
(declaration_list (declaration declarator: (identifier) @name) @definition.variable)

; Lua-style `API int (name) (...)` declarations.
(declaration declarator: (function_declarator declarator: (parenthesized_declarator (identifier) @name))) @definition.function
(declaration declarator: (pointer_declarator declarator: (function_declarator declarator: (parenthesized_declarator (identifier) @name)))) @definition.function

; File-level tables (`static const Reg funcs[] = {...}`): their entries are references.
((declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @_top @definition.variable (#parent? @_top "translation_unit"))
((declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @_top @definition.variable (#parent? @_top "translation_unit"))
((preproc_ifdef (declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @definition.variable) (#outside? @definition.variable "compound_statement"))
((preproc_ifdef (declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @definition.variable) (#outside? @definition.variable "compound_statement"))
(declaration_list (declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @name))) @definition.variable)
(declaration_list (declaration declarator: (init_declarator declarator: (array_declarator declarator: (array_declarator declarator: (identifier) @name)))) @definition.variable)

(preproc_include path: (_) @import.tree) @import

(call_expression function: (identifier) @name) @reference.call
(call_expression function: (field_expression argument: (_) @qualifier field: (field_identifier) @name)) @reference.call
(type_identifier) @name @reference.type

(parameter_declaration type: (_) @binding.type declarator: (identifier) @binding.name) @binding
(parameter_declaration type: (_) @binding.type declarator: (pointer_declarator declarator: (identifier) @binding.name)) @binding
(parameter_declaration type: (_) @binding.type declarator: (pointer_declarator declarator: (pointer_declarator) @binding.name)) @binding
(declaration type: (_) @binding.type declarator: (identifier) @binding.name) @binding
(declaration type: (_) @binding.type declarator: (pointer_declarator declarator: (identifier) @binding.name)) @binding
(declaration type: (_) @binding.type declarator: (pointer_declarator declarator: (pointer_declarator) @binding.name)) @binding
(declaration type: (_) @binding.type declarator: (init_declarator declarator: (identifier) @binding.name)) @binding
(declaration
  type: (_) @binding.type
  declarator: (init_declarator declarator: (pointer_declarator declarator: (identifier) @binding.name))) @binding
(declaration
  type: (_) @binding.type
  declarator: (init_declarator declarator: (pointer_declarator declarator: (pointer_declarator) @binding.name))) @binding

(field_declaration type: (_) @field.type declarator: (field_identifier) @field.name) @field
(field_declaration type: (_) @field.type declarator: (pointer_declarator declarator: (field_identifier) @field.name)) @field
(field_declaration type: (_) @field.type declarator: (pointer_declarator declarator: (pointer_declarator) @field.name)) @field

(call_expression
  function: (identifier) @_getenv
  arguments: (argument_list . (string_literal) @env.name)
  (#any-of? @_getenv "getenv" "secure_getenv")) @env

; Identifiers used as values: arguments (function pointers, constants), returns, initializers.
(argument_list (identifier) @name @reference.value)
(return_statement (identifier) @name @reference.value)
(init_declarator value: (identifier) @name @reference.value)
(initializer_list (identifier) @name @reference.value)
(initializer_pair value: (identifier) @name @reference.value)
(binary_expression [left: (identifier) right: (identifier)] @name @reference.value)
(case_statement value: (identifier) @name @reference.value)

(class_interface . (identifier) @name) @definition.class
(class_implementation . (identifier) @name) @definition.class
(protocol_declaration . (identifier) @name) @definition.interface
(method_declaration (method_type) . (identifier) @name) @definition.method
(method_declaration . (identifier) @name) @definition.method
(method_definition (method_type) . (identifier) @name) @definition.method
(method_definition . (identifier) @name) @definition.method
(method_definition (method_type (type_name (type_identifier) @return.type))) @return
(class_interface superclass: (identifier) @name) @reference.inherit
(class_interface (parameterized_arguments (type_name (type_identifier) @name))) @reference.implement
(protocol_declaration (protocol_reference_list (identifier) @name)) @reference.inherit
(message_expression receiver: (_) @qualifier method: (identifier) @name) @reference.call
; A selector expression uses the complete selector identity, captured from the node text.
(selector_expression) @name @reference.value
(argument_list (pointer_expression argument: (identifier) @name) @reference.value)
(initializer_list (pointer_expression argument: (identifier) @name) @reference.value)
(initializer_pair value: (pointer_expression argument: (identifier) @name) @reference.value)
(assignment_expression right: (identifier) @name @reference.value)
(assignment_expression right: (pointer_expression argument: (identifier) @name) @reference.value)
(conditional_expression consequence: (identifier) @name @reference.value)
(conditional_expression alternative: (identifier) @name @reference.value)
; Properties are fields of their class: `self.cache` receivers resolve through their type.
(property_declaration
  (struct_declaration (type_identifier) @field.type (struct_declarator (pointer_declarator declarator: (identifier) @field.name)))) @field
(property_declaration
  (struct_declaration (type_identifier) @field.type (struct_declarator (identifier) @field.name))) @field
; `for (Part *part in all)`.
(for_statement type: (_) @binding.type (pointer_declarator declarator: (identifier) @binding.name)) @binding
; `id<Form> form` is whatever conforms to the protocol.
(declaration
  type: (typedefed_specifier (protocol_reference_list . (identifier) @binding.type))
  declarator: (identifier) @binding.name) @binding
(declaration
  type: (typedefed_specifier (protocol_reference_list . (identifier) @binding.type))
  declarator: (init_declarator declarator: (identifier) @binding.name)) @binding
(parameter_declaration
  type: (typedefed_specifier (protocol_reference_list . (identifier) @binding.type))
  declarator: (identifier) @binding.name) @binding
(method_parameter
  (method_type (type_name (typedefed_specifier (protocol_reference_list . (identifier) @binding.type))))
  (identifier) @binding.name) @binding
(property_declaration
  (struct_declaration
    (typedefed_specifier (protocol_reference_list . (identifier) @field.type))
    (struct_declarator (identifier) @field.name))) @field
(method_parameter
  (method_type (type_name (type_identifier) @binding.type))
  (identifier) @binding.name) @binding
