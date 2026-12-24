; Lua facts for the extraction engine (src/extract/engine.rs capture convention).

(function_declaration name: (identifier) @name) @definition.function
(function_declaration name: (dot_index_expression field: (identifier) @name)) @definition.function
(function_declaration name: (method_index_expression method: (identifier) @name)) @definition.function

; Functions as values: `M.open = function(a)`, `local open = function(a)`, `open = function(a)`,
; one name for one function.
(variable_declaration (assignment_statement
  (variable_list . (identifier) @name . (attribute)? .)
  (expression_list . (function_definition) .))) @definition.function
((assignment_statement
  (variable_list . [(identifier) @name (dot_index_expression field: (identifier) @name)] .)
  (expression_list . (function_definition) .)) @definition.function
  (#parent? @definition.function "chunk"))
((assignment_statement
  (variable_list . [(identifier) @name (dot_index_expression field: (identifier) @name)] .)
  (expression_list . (function_definition) .)) @definition.function
  (#parent? @definition.function "block"))
; `local M = { open = function(a) end }` of the file and the table that it returns.
((variable_declaration (assignment_statement
  (variable_list . (identifier) . (attribute)? .)
  (expression_list . (table_constructor
    (field name: (identifier) @name value: (function_definition)) @definition.function) .))) @_top
  (#parent? @_top "chunk"))
((return_statement (expression_list . (table_constructor
  (field name: (identifier) @name value: (function_definition)) @definition.function) .)) @_top
  (#parent? @_top "chunk"))

; The scope pass pairs each local with its own initializer, including require aliases.
; Every `require "x"`: statements, arguments (`setmetatable(t, require "x")`) and member access
; (`require("x").f`).
((function_call
    name: (identifier) @_require
    arguments: (arguments (string content: (string_content) @import.path)))
  (#eq? @_require "require")) @import

(function_call name: (identifier) @name) @reference.call
(function_call name: (dot_index_expression table: (_) @qualifier field: (identifier) @name)) @reference.call
(function_call name: (method_index_expression table: (_) @qualifier method: (identifier) @name)) @reference.call

(function_call
  name: (dot_index_expression table: (identifier) @_os field: (identifier) @_getenv)
  arguments: (arguments . (string content: (string_content) @env.name))
  (#eq? @_os "os")
  (#eq? @_getenv "getenv")) @env

; Identifiers used as values: arguments.
(arguments (identifier) @name @reference.value)

; Constants of a file: a literal, a filled table or a name in capitals (`local LIMIT = 5`).
((variable_declaration (assignment_statement
  (variable_list . (identifier) @name . (attribute)? .)
  (expression_list . [(number) (string) (true) (false) (unary_expression) (table_constructor (field))] .))) @definition.constant @_top
  (#parent? @_top "chunk"))
((variable_declaration (assignment_statement
  (variable_list . (identifier) @name . (attribute)? .)
  (expression_list . [(binary_expression) (parenthesized_expression)] .))) @definition.constant @_top
  (#parent? @_top "chunk") (#match? @name "^[A-Z][A-Z0-9_]+$"))
((assignment_statement
  (variable_list . (identifier) @name .)
  (expression_list . [(number) (string) (true) (false) (unary_expression) (table_constructor (field))] .)) @definition.variable @_top
  (#parent? @_top "chunk"))
; `local LOW, HIGH = 1, 9`
((variable_declaration (assignment_statement
  (variable_list (identifier) (identifier) @name)
  (expression_list . [(number) (string) (true) (false) (unary_expression) (table_constructor (field))] [(number) (string) (true) (false) (unary_expression) (table_constructor (field))] .))) @definition.constant @_top
  (#parent? @_top "chunk"))
