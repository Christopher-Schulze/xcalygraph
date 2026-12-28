; C facts for the extraction engine (src/extract/engine.rs capture convention). Prototypes are
; definitions without a body and get the declaration flag (src/extract/lang/c.rs).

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
(argument_list (pointer_expression argument: (identifier) @name) @reference.value)
(initializer_list (pointer_expression argument: (identifier) @name) @reference.value)
(initializer_pair value: (pointer_expression argument: (identifier) @name) @reference.value)
(assignment_expression right: (identifier) @name @reference.value)
(assignment_expression right: (pointer_expression argument: (identifier) @name) @reference.value)
(conditional_expression consequence: (identifier) @name @reference.value)
(conditional_expression alternative: (identifier) @name @reference.value)
