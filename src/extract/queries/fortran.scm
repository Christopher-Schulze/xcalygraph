; Fortran facts for the extraction engine (src/extract/engine.rs capture convention).

(module (module_statement (name) @name)) @definition.module
(submodule (submodule_statement (name) @name)) @definition.module
(program (program_statement (name) @name)) @definition.module
(program) @entry
(subroutine (subroutine_statement name: (name) @name)) @definition.function
(function (function_statement name: (name) @name)) @definition.function
(module_procedure (module_procedure_statement name: (name) @name)) @definition.function
(derived_type_definition (derived_type_statement (type_name) @name)) @definition.struct
(derived_type_statement (base_type_specifier (identifier) @name)) @reference.inherit

; `procedure :: get => list_get, size` and `generic :: add => add_one, add_all`
(derived_type_procedures (procedure_statement declarator: (binding (binding_name (identifier) @name)) @definition.method))
(derived_type_procedures (procedure_statement declarator: (method_name) @name @definition.method))
(derived_type_procedures (generic_statement declarator: (binding_list (binding_name (identifier) @name)) @definition.method))
; `interface to_text` stands for the procedures it lists.
(interface (interface_statement (name) @name)) @definition.interface

(use_statement (module_name) @import.path) @import
(include_statement path: (filename) @import.path) @import

(subroutine_call subroutine: (identifier) @name) @reference.call
(subroutine_call subroutine: (derived_type_member_expression . (_) @qualifier (type_member) @name .)) @reference.call
(call_expression . (derived_type_member_expression . (_) @qualifier (type_member) @name .)) @reference.call
(call_expression . (identifier) @name) @reference.call
(derived_type name: (type_name) @name) @reference.type

(subroutine_call
  subroutine: (identifier) @_getenv
  (argument_list . (string_literal) @env.name)
  (#match? @_getenv "^(?i)get_environment_variable$")) @env

; Constants and variables of a module; the later pattern decides the kind.
; `procedure :: load` declares no variable.
(module (variable_declaration type: [(intrinsic_type) (derived_type)] declarator: (init_declarator left: (identifier) @name) @definition.variable))
(module (variable_declaration type: [(intrinsic_type) (derived_type)] declarator: (identifier) @name @definition.variable))
(module (variable_declaration type: [(intrinsic_type) (derived_type)] declarator: (sized_declarator . (identifier) @name) @definition.variable))
([(module (variable_declaration
    attribute: (type_qualifier) @_parameter
    declarator: (init_declarator left: (identifier) @name) @definition.constant))
  (program (variable_declaration
    attribute: (type_qualifier) @_parameter
    declarator: (init_declarator left: (identifier) @name) @definition.constant))]
  (#match? @_parameter "^(?i)parameter$"))
