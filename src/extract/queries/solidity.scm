; Solidity facts for the extraction engine (src/extract/engine.rs capture convention).

(contract_declaration name: (identifier) @name) @definition.class
(interface_declaration name: (identifier) @name) @definition.interface
(library_declaration name: (identifier) @name) @definition.class
(struct_declaration name: (identifier) @name) @definition.struct
(enum_declaration name: (identifier) @name) @definition.enum
(event_definition name: (identifier) @name) @definition.type
(error_declaration name: (identifier) @name) @definition.type
(user_defined_type_definition name: (identifier) @name) @definition.type
(enum_value) @name @definition.constant
(constant_variable_declaration name: (identifier) @name) @definition.constant
(constructor_definition "constructor" @name) @definition.function
(fallback_receive_definition ["fallback" "receive"] @name) @definition.function
(function_definition name: (identifier) @name) @definition.function
(modifier_definition name: (identifier) @name) @definition.function
(state_variable_declaration name: (identifier) @name) @definition.variable
(state_variable_declaration type: (type_name) @field.type name: (identifier) @field.name) @field
(struct_member type: (type_name) @field.type name: (identifier) @field.name) @field
(inheritance_specifier ancestor: (user_defined_type (identifier) @name)) @reference.inherit

(import_directive source: (string) @import.path) @import

(call_expression function: (expression (identifier) @name)) @reference.call
(call_expression function: (expression (member_expression object: (_) @qualifier property: (identifier) @name))) @reference.call
(emit_statement name: (expression (identifier) @name)) @reference.call
(revert_statement error: (expression (identifier) @name)) @reference.call
(modifier_invocation (identifier) @name) @reference.call
(user_defined_type (identifier) @name) @reference.type
; Every read name of an expression: `total += n`, `balances[msg.sender]`, `rows.length`.
((expression . (identifier) @name .) @reference.value (#not-eq? @name "_"))
((member_expression object: (identifier) @name) @reference.value (#match? @name "^[a-z_$]"))
; `revert(Denied.selector)` names an error, an event or an interface.
((member_expression object: (identifier) @name property: (identifier) @_member) @reference.type (#eq? @_member "selector") (#match? @name "^[A-Z]"))
(parameter name: (identifier) @local)
(variable_declaration name: (identifier) @local)

; The type itself, not the key of a mapping.
(parameter type: (type_name . (user_defined_type (identifier) @binding.type .) .) name: (identifier) @binding.name) @binding
(variable_declaration type: (type_name . (user_defined_type (identifier) @binding.type .) .) name: (identifier) @binding.name) @binding
