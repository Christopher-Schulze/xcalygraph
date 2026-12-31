; Rust facts for the extraction engine (src/extract/engine.rs capture convention).

(function_item name: (identifier) @name) @definition.function
(function_item return_type: (_) @return.type) @return
(function_signature_item name: (identifier) @name) @definition.function
(function_signature_item return_type: (_) @return.type) @return
(struct_item name: (type_identifier) @name) @definition.struct
(union_item name: (type_identifier) @name) @definition.struct
(enum_item name: (type_identifier) @name) @definition.enum
; Enum variants are constants owned by the enum (the JVM `enum_constant` precedent): unit,
; tuple and struct variants alike. `Type::ASSOC` shares the syntax; resolution disambiguates.
(enum_variant name: (identifier) @name) @definition.constant
(trait_item name: (type_identifier) @name) @definition.trait
(type_item name: (type_identifier) @name) @definition.type
(trait_item body: (declaration_list
  (associated_type name: (type_identifier) @name) @definition.type))
(const_item name: (identifier) @name) @definition.constant
(static_item name: (identifier) @name) @definition.variable
(macro_definition name: (identifier) @name) @definition.macro
(mod_item name: (identifier) @name) @definition.module

((attribute_item
  (attribute
    (identifier) @_attribute
    value: [(string_literal) (raw_string_literal)] @name))
 (#eq? @_attribute "path")) @reference.path

(impl_item type: (_) @impl.type) @impl
(impl_item trait: (_) @impl.trait type: (_) @impl.type) @impl
(trait_item bounds: (trait_bounds [(type_identifier) (scoped_type_identifier)] @name) @reference.inherit)

; Generic parameter names are scoped markers; bounded references connect each parameter to its
; source trait without treating it as a concrete implementation.
(function_item
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @name) @reference.implement))
(function_item
  type_parameters: (type_parameters
    (type_parameter
      name: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
[
  (struct_item type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @name) @reference.implement))
  (union_item type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @name) @reference.implement))
  (enum_item type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @name) @reference.implement))
  (trait_item type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @name) @reference.implement))
  (type_item type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @name) @reference.implement))
  (associated_type type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @name) @reference.implement))
]
[
  (struct_item type_parameters: (type_parameters
    (type_parameter
      name: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
  (union_item type_parameters: (type_parameters
    (type_parameter
      name: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
  (enum_item type_parameters: (type_parameters
    (type_parameter
      name: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
  (trait_item type_parameters: (type_parameters
    (type_parameter
      name: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
]
[
  (struct_item (where_clause
    (where_predicate
      left: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
  (union_item (where_clause
    (where_predicate
      left: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
  (enum_item (where_clause
    (where_predicate
      left: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
  (trait_item (where_clause
    (where_predicate
      left: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
]
(function_item
  (where_clause
    (where_predicate
      left: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement)))
(impl_item
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @name) @reference.implement)
  body: (declaration_list (function_item name: (identifier) @generic.scope)))
(impl_item
  type_parameters: (type_parameters
    (type_parameter
      name: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement))
  body: (declaration_list (function_item name: (identifier) @generic.scope)))
(impl_item
  (where_clause
    (where_predicate
      left: (type_identifier) @qualifier
      bounds: (trait_bounds [(type_identifier) (scoped_type_identifier) (generic_type)] @name)
        @reference.implement))
  body: (declaration_list (function_item name: (identifier) @generic.scope)))

(use_declaration (visibility_modifier) @import.reexport argument: (_) @import.tree) @import
(use_declaration argument: (_) @import.tree) @import
(extern_crate_declaration (visibility_modifier)? @import.reexport name: (identifier) @import.path alias: (identifier)? @import.alias) @import

(call_expression function: (identifier) @name) @reference.call
(call_expression function: (scoped_identifier !path name: (identifier) @name)) @reference.call
(call_expression
  function: (scoped_identifier path: (_) @qualifier name: (identifier) @name)) @reference.call
(call_expression
  function: (field_expression value: (_) @qualifier field: (field_identifier) @name)) @reference.call
(call_expression
  function: (generic_function function: (identifier) @name)) @reference.call
(call_expression
  function: (generic_function
    function: (scoped_identifier path: (_) @qualifier name: (identifier) @name))) @reference.call
(call_expression
  function: (generic_function
    function: (field_expression value: (_) @qualifier field: (field_identifier) @name))) @reference.call
; Operators call a method of the operand's type (`Instant + Duration` calls `add`).
(binary_expression
  left: [(identifier) (self) (field_expression) (call_expression) (try_expression)] @qualifier
  operator: ["+" "-" "*" "/" "%" "&" "|" "^" "<<" ">>"] @name) @reference.operator
(binary_expression
  left: (reference_expression
    value: [(identifier) (self) (field_expression) (call_expression)] @qualifier)
  operator: ["+" "-" "*" "/" "%" "&" "|" "^" "<<" ">>"] @name) @reference.operator
(binary_expression
  left: (unary_expression "*" [(identifier) (self) (field_expression) (call_expression)] @qualifier)
  operator: ["+" "-" "*" "/" "%" "&" "|" "^" "<<" ">>"] @name) @reference.operator
(compound_assignment_expr
  left: [(identifier) (self) (field_expression) (call_expression)] @qualifier
  operator: _ @name) @reference.operator
(compound_assignment_expr
  left: (unary_expression "*" [(identifier) (self) (field_expression) (call_expression)] @qualifier)
  operator: _ @name) @reference.operator
(unary_expression
  ["-" "!" "*"] @name . [(identifier) (self) (field_expression) (call_expression) (try_expression)] @qualifier) @reference.operator
(index_expression . [(identifier) (self) (field_expression) (call_expression) (try_expression)] @qualifier "[" @name) @reference.operator
(macro_invocation macro: (identifier) @name) @reference.call
(macro_invocation
  macro: (scoped_identifier path: (_) @qualifier name: (identifier) @name)) @reference.call
(type_identifier) @name @reference.type
(scoped_type_identifier path: (_) @qualifier name: (type_identifier) @name) @reference.type
(generic_type_with_turbofish
  type: (scoped_identifier path: (_) @qualifier name: (identifier) @name)) @reference.type

(parameter pattern: (identifier) @binding.name type: (_) @binding.type) @binding
(let_declaration pattern: (identifier) @binding.name) @binding
; Names bound by a tuple-struct pattern: typed from the enum variant declaration when the
; pattern path and match scrutinee identify it, limited to their arm or consequence.
(tuple_struct_pattern type: (_) @binding.variant [
  (identifier) @binding.name @binding.pattern @binding
  (ref_pattern (identifier) @binding.name @binding.pattern @binding)
  (mut_pattern (identifier) @binding.name @binding.pattern @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.pattern @binding))
])
; Tuple fields of enum variants, one match per field: `Variant(T0, T1)` yields two.
(enum_variant name: (identifier) @variant.name
  body: (ordered_field_declaration_list type: (_) @variant.type @variant))
(let_declaration pattern: (identifier) @binding.name type: (_) @binding.type) @binding
; Loop variables over a named collection: `for x in items`, `&items`, `items.iter()`.
(for_expression
  pattern: (identifier) @binding.name
  value: (identifier) @binding.range) @binding
(for_expression
  pattern: (identifier) @binding.name
  value: (reference_expression value: (identifier) @binding.range)) @binding
(for_expression
  pattern: (identifier) @binding.name
  value: (call_expression
    function: (field_expression value: (identifier) @binding.range field: (field_identifier) @_iter)
    (#eq? @_iter "iter"))) @binding
(let_declaration
  pattern: (identifier) @binding.name
  value: (struct_expression name: (_) @binding.ctor)) @binding
(let_declaration
  pattern: (identifier) @binding.name
  value: [(call_expression function: (scoped_identifier) @binding.call)
          (try_expression (call_expression function: (scoped_identifier) @binding.call))]) @binding
(let_declaration
  pattern: (identifier) @binding.name
  value: [(call_expression function: (identifier) @binding.call)
          (try_expression (call_expression function: (identifier) @binding.call))]) @binding

; `let x = recv.method()?;`: a member chain whose result types the variable.
(let_declaration
  pattern: (identifier) @binding.name
  value: [(call_expression) (field_expression) (try_expression) (await_expression)
          (reference_expression) (index_expression) (identifier) (self)
          (if_expression) (match_expression) (unsafe_block)] @binding.chain) @binding
(for_expression pattern: (identifier) @binding.name value: (_) @binding.chain) @binding
(for_expression pattern: (mut_pattern (identifier) @binding.name) value: (_) @binding.chain) @binding
; Names inside tuple, slice, field and reference patterns and untyped closure parameters: typed by the value the
; pattern takes apart.
(tuple_pattern [
  (identifier) @binding.name @binding.leaf @binding
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (mut_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
])
(slice_pattern [
  (identifier) @binding.name @binding.leaf @binding
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (mut_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
])
(field_pattern name: (shorthand_field_identifier) @binding.name @binding.leaf @binding)
(field_pattern pattern: [
  (identifier) @binding.name @binding.leaf @binding
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (mut_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
])
(reference_pattern [
  (identifier) @binding.name @binding.leaf @binding
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
])
(for_expression pattern: [
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
])
(let_declaration pattern: [
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
])
(match_pattern !condition . [
  (identifier) @binding.name @binding.leaf @binding
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (mut_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
])
; The guard of `_ if ready` is no pattern: something has to stand before it.
(match_pattern . [
  (identifier) @binding.name @binding.leaf @binding
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (mut_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
] condition: (_))
(closure_parameters [
  (identifier) @binding.name @binding.leaf @binding
  (ref_pattern (identifier) @binding.name @binding.leaf @binding)
  (mut_pattern (identifier) @binding.name @binding.leaf @binding)
  (ref_pattern (mut_pattern (identifier) @binding.name @binding.leaf @binding))
])

(field_declaration name: (field_identifier) @field.name type: (_) @field.type) @field
; Fields of `struct Wrapper(Inner)`, named by position.
(struct_item body: (ordered_field_declaration_list type: (_) @field.type @field))

(call_expression
  function: (scoped_identifier path: (_) @_path name: (identifier) @_fn)
  arguments: (arguments . (string_literal) @env.name)
  (#match? @_path "(^|::)env$")
  (#any-of? @_fn "var" "var_os")) @env
(macro_invocation
  macro: (identifier) @_macro
  (token_tree . (string_literal) @env.name)
  (#any-of? @_macro "env" "option_env")) @env

; Identifiers used as values in callback positions: arguments, literals, returns, assignments,
; results of a match arm.
(match_arm value: (identifier) @name @reference.value)
(arguments (identifier) @name @reference.value)
(field_initializer value: (identifier) @name @reference.value)
(let_declaration value: (identifier) @name @reference.value)
(return_expression (identifier) @name @reference.value)
(reference_expression value: (identifier) @name @reference.value)
((tuple_expression (identifier) @name @reference.value) (#not-eq? @name "_"))
((array_expression (identifier) @name @reference.value) (#not-eq? @name "_"))
(generic_function function: (identifier) @name @reference.value)
; A constant, unit struct or variant counts wherever an expression or pattern names it
; (`names_value` in `src/extract/lang/rust.rs`).
((identifier) @name @reference.value (#match? @name "^[A-Z]"))

; Macro and attribute arguments (`vec![f(x)]`, `assert_eq!(parse(x), Store::open(p))`) are
; unparsed token trees: `macro_facts` (`src/extract/fast/rust.rs`) reads their calls, paths and
; types for both extraction paths.
[
  (macro_invocation (token_tree) @macro.tokens)
  (macro_rule right: (token_tree) @macro.tokens)
  (attribute arguments: (token_tree) @macro.tokens)
]
(shorthand_field_initializer (identifier) @name @reference.value)
; Scoped paths in expression and pattern position carry two relations: the head names its
; type or module (`Type::assoc` uses the type), and the leaf is the precise target with the
; path as qualifier (`Enum::Variant` uses the variant). The engine drops nested path segments,
; call functions, macro paths and use trees for the value capture
; (`src/extract/engine.rs`, the rust scoped-identifier filter).
(scoped_identifier path: (identifier) @name) @reference.type
((scoped_identifier
  path: (scoped_identifier
    path: (_) @qualifier
    name: (identifier) @name)) @reference.type
 (#match? @name "^[A-Z]")
 (#not-match? @name "^(Self|default|union)$"))
(tuple_struct_pattern type: (scoped_identifier path: (identifier) @name)) @reference.type
((scoped_type_identifier
  path: (scoped_identifier
    path: (_) @qualifier
    name: (identifier) @name)) @reference.type
 (#match? @name "^[A-Z]")
 (#not-match? @name "^(Self|default|union)$"))
; `Enum::Variant { .. }` and associated types: the head names its type there, too.
((scoped_type_identifier path: (identifier) @name) @reference.type
 (#match? @name "^[A-Z]")
 (#not-match? @name "^(Self|default|union)$"))
(scoped_identifier path: (_) @qualifier name: (identifier) @name) @reference.value
