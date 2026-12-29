; Julia facts for the extraction engine (src/extract/engine.rs capture convention).

(module_definition name: (identifier) @name) @definition.module
; `f(x)`, `Base.f(x)`, `Stack{T}(x)`, `==(a, b)`, `(+)(a, b)` and `Base.:(==)(a, b)`, with a result type and
; type variables behind them.
(function_definition (signature (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)]))) @definition.function
(function_definition (signature (where_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)])))) @definition.function
(function_definition (signature (typed_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)])))) @definition.function
(function_definition (signature (where_expression . (typed_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)]))))) @definition.function
(function_definition (signature (where_expression . (where_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)]))))) @definition.function
(function_definition (signature (where_expression . (where_expression . (typed_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)])))))) @definition.function
; `function density end` declares a function without a method.
(function_definition (signature . (identifier) @name .)) @definition.function
; Short form `f(x) = ...` and method extensions `Base.show(io, x) = ...`.
(assignment . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)]) (operator)) @definition.function
(assignment . (where_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)])) (operator)) @definition.function
(assignment . (typed_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)])) (operator)) @definition.function
(assignment . (where_expression . (typed_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)]))) (operator)) @definition.function
(assignment . (where_expression . (where_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)]))) (operator)) @definition.function
(assignment . (where_expression . (where_expression . (typed_expression . (call_expression . [(identifier) @name (field_expression (identifier) @name .) (parametrized_type_expression . (identifier) @name) (operator) @name (parenthesized_expression . (operator) @name .) (field_expression (quote_expression [(operator) @name (parenthesized_expression (operator) @name)]) .)])))) (operator)) @definition.function
; Declared argument bindings let call resolution use the type evidence already present in a signature.
(function_definition (signature (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding))))
(function_definition (signature (where_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding)))))
(function_definition (signature (typed_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding)))))
(function_definition (signature (where_expression (typed_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding))))))
(function_definition (signature (where_expression (where_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding))))))
(function_definition (signature (where_expression (where_expression (typed_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding)))))))
(assignment . (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding)) (operator))
(assignment . (where_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding))) (operator))
(assignment . (typed_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding))) (operator))
(assignment . (where_expression (typed_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding)))) (operator))
(assignment . (where_expression (where_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding)))) (operator))
(assignment . (where_expression (where_expression (typed_expression (call_expression (argument_list (typed_expression (identifier) @binding.name (_) @binding.type) @binding))))) (operator))
(macro_definition (signature (call_expression . (identifier) @name))) @definition.macro
(struct_definition (type_head (identifier) @name)) @definition.struct
(struct_definition (type_head (binary_expression . (identifier) @name))) @definition.struct
(struct_definition (type_head (binary_expression (operator) (identifier) @name)) @reference.inherit)
(abstract_definition (type_head (identifier) @name)) @definition.interface
(abstract_definition (type_head (binary_expression . (identifier) @name))) @definition.interface
; `struct Pair{K, V} <: Entry{K}`
(struct_definition (type_head (parametrized_type_expression . (identifier) @name))) @definition.struct
(struct_definition (type_head (binary_expression . (parametrized_type_expression . (identifier) @name)))) @definition.struct
(struct_definition (type_head (binary_expression (operator) (parametrized_type_expression . (identifier) @name))) @reference.inherit)
(abstract_definition (type_head (parametrized_type_expression . (identifier) @name))) @definition.interface
(abstract_definition (type_head (binary_expression . (parametrized_type_expression . (identifier) @name)))) @definition.interface
(abstract_definition (type_head (binary_expression (operator) (identifier) @name)) @reference.inherit)
(struct_definition (type_head (binary_expression (operator) (field_expression value: (_) @qualifier (identifier) @name .))) @reference.inherit)
(struct_definition (type_head (binary_expression (operator) (parametrized_type_expression . (field_expression value: (_) @qualifier (identifier) @name .)))) @reference.inherit)
(abstract_definition (type_head (binary_expression (operator) (field_expression value: (_) @qualifier (identifier) @name .))) @reference.inherit)
(abstract_definition (type_head (binary_expression (operator) (parametrized_type_expression . (field_expression value: (_) @qualifier (identifier) @name .)))) @reference.inherit)
(abstract_definition (type_head (binary_expression (operator) (parametrized_type_expression . (identifier) @name))) @reference.inherit)
(const_statement (assignment . (identifier) @name)) @definition.constant
(const_statement (assignment . (parametrized_type_expression . (identifier) @name))) @definition.constant
(const_statement (assignment . [(open_tuple (identifier) @name) (tuple_expression (identifier) @name)])) @definition.constant

; One import per module (`using A, B`).
(using_statement [(identifier) (scoped_identifier)] @import.path @import)
(using_statement (selected_import . (_) @import.path)) @import
(import_statement [(identifier) (scoped_identifier)] @import.path @import)
(import_statement (selected_import (import_path) @import.path)) @import
(call_expression
  (identifier) @_include
  (argument_list . (string_literal (content) @import.path))
  (#eq? @_include "include")) @import

(call_expression . (identifier) @name (argument_list) @call.arguments) @reference.call
(call_expression . (parametrized_type_expression . (identifier) @name) (argument_list) @call.arguments) @reference.call
(call_expression . (parametrized_type_expression . (field_expression value: (_) @qualifier (identifier) @name .)) (argument_list) @call.arguments) @reference.call
(call_expression . (field_expression value: (_) @qualifier (identifier) @name .) (argument_list) @call.arguments) @reference.call
(binary_expression (operator) @_pipe . (identifier) @name (#eq? @_pipe "|>")) @reference.call
(typed_expression (_) (identifier) @name) @reference.type
(parametrized_type_expression . (identifier) @name) @reference.type

(index_expression
  (identifier) @_env
  (vector_expression . (string_literal (content) @env.name))
  (#eq? @_env "ENV")) @env
(call_expression
  (identifier) @_get
  (argument_list . (identifier) @_env . (string_literal (content) @env.name))
  (#eq? @_get "get")
  (#eq? @_env "ENV")) @env
