; R facts for the extraction engine (src/extract/engine.rs capture convention).

(binary_operator lhs: (identifier) @name operator: ["<-" "=" "<<-"] rhs: (function_definition)) @definition.function
(binary_operator lhs: (string (string_content) @name) operator: ["<-" "="] rhs: (function_definition)) @definition.function

(call
  function: (identifier) @_source
  arguments: (arguments . (argument value: (string (string_content) @import.path)))
  (#any-of? @_source "source" "sys.source")) @import
(call
  function: (identifier) @_library
  arguments: (arguments . (argument value: [(identifier) (string (string_content))] @import.path))
  (#any-of? @_library "library" "require" "requireNamespace")) @import

(call function: (identifier) @name) @reference.call
(call function: (namespace_operator lhs: (identifier) @qualifier rhs: (identifier) @name)) @reference.call
; Functions passed by name: `lapply(xs, helper)`, `do.call(helper, args)`.
(arguments (argument value: (identifier) @name) @reference.value)

(call
  function: (identifier) @_getenv
  arguments: (arguments . (argument value: (string (string_content) @env.name)))
  (#eq? @_getenv "Sys.getenv")) @env

; Constants of a file: a literal, `c(..)`, `list(..)` or a name in capitals (`LIMIT <- 5`).
(program (binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: [(float) (integer) (complex) (string) (true) (false) (unary_operator)]) @definition.constant)
(program (binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: (call function: (identifier) @_build)) @definition.constant
  (#any-of? @_build "c" "list"))
(program (binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: [(call) (binary_operator) (identifier) (subset) (subset2) (extract_operator)]) @definition.constant
  (#match? @name "^[A-Z][A-Z0-9_.]+$"))
