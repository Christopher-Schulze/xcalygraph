; Objective-C facts for the extraction engine (src/extract/engine.rs capture convention): the C
; patterns (the grammar extends C) plus classes, protocols, methods and messages. Methods are
; named by their first selector part.

; Everything that a declarator names, at any depth of stars and brackets: functions, prototypes,
; variables outside of functions, members and types. `declared_kind` in the engine tells which.
(function_definition declarator: (_) @name) @definition.declarator
(declaration declarator: (_) @name) @definition.declarator
(type_definition declarator: (_) @name) @definition.declarator
(function_definition type: (type_identifier) @return.type) @return
(function_definition type: (struct_specifier name: (type_identifier) @return.type)) @return
(struct_specifier name: (type_identifier) @name body: (_)) @definition.struct
(union_specifier name: (type_identifier) @name body: (_)) @definition.struct
(enum_specifier name: (type_identifier) @name body: (_)) @definition.enum
(enumerator name: (identifier) @name) @definition.constant
(preproc_def name: (identifier) @name) @definition.macro
(preproc_function_def name: (identifier) @name) @definition.macro

(preproc_include path: (_) @import.tree) @import
(module_import) @import.tree @import

(call_expression function: (identifier) @name) @reference.call
(call_expression function: (field_expression argument: (_) @qualifier field: (field_identifier) @name)) @reference.call
(type_identifier) @name @reference.type

; Names with their type at any depth of stars and brackets.
(parameter_declaration type: (_) @binding.type declarator: (_) @binding.name) @binding
(declaration type: (_) @binding.type declarator: (_) @binding.name) @binding

(field_declaration type: (_) @field.type declarator: (_) @field.name) @field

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

(class_interface "@interface" . (identifier) @name) @definition.class
(class_implementation "@implementation" . (identifier) @name) @definition.class
(protocol_declaration "@protocol" . (identifier) @name) @definition.interface
(method_declaration (method_type) . (identifier) @name) @definition.method
(method_declaration . (identifier) @name) @definition.method
(method_definition (method_type) . (identifier) @name) @definition.method
(method_definition . (identifier) @name) @definition.method
(method_definition (method_type (type_name (type_identifier) @return.type))) @return
(class_interface superclass: (identifier) @name) @reference.inherit
(class_interface (parameterized_arguments (type_name (type_identifier) @name))) @reference.implement
(protocol_declaration (protocol_reference_list (identifier) @name)) @reference.inherit
; `[row add:a to:b]` is one call. Its first word names the method, all words are its identity.
(message_expression receiver: (_) @qualifier . method: (identifier) @name) @reference.call
; A selector expression uses the complete selector identity, captured from the node text.
(selector_expression) @name @reference.value
(argument_list (pointer_expression argument: (identifier) @name) @reference.value)
(initializer_list (pointer_expression argument: (identifier) @name) @reference.value)
(initializer_pair value: (pointer_expression argument: (identifier) @name) @reference.value)
(assignment_expression right: (identifier) @name @reference.value)
(assignment_expression right: (pointer_expression argument: (identifier) @name) @reference.value)
(conditional_expression consequence: (identifier) @name @reference.value)
(conditional_expression alternative: (identifier) @name @reference.value)
; Properties and variables of a class are its fields: `self.cache` and `_cache` receivers resolve
; through their type.
(struct_declaration
  [(type_identifier) (primitive_type) (sized_type_specifier) (generic_specifier)
    (typedefed_specifier) (struct_specifier) (enum_specifier) (union_specifier)] @field.type
  (struct_declarator (_) @field.name)) @field
(struct_declaration
  (typedefed_specifier (protocol_reference_list . (identifier) @field.type))
  (struct_declarator (identifier) @field.name)) @field
; `for (Part *part in all)`.
(for_statement type: (_) @binding.type (pointer_declarator declarator: (identifier) @binding.name)) @binding
(for_statement
  type: (typedefed_specifier (protocol_reference_list . (identifier) @binding.type))
  . (identifier) @binding.name) @binding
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
(method_parameter
  (method_type (type_name (type_identifier) @binding.type))
  (identifier) @binding.name) @binding
