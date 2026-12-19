; Lua facts for the extraction engine (src/extract/engine.rs capture convention).

(function_declaration name: (identifier) @name) @definition.function
(function_declaration name: (dot_index_expression field: (identifier) @name)) @definition.function
(function_declaration name: (method_index_expression method: (identifier) @name)) @definition.function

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
