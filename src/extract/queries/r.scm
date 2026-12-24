; R facts for the extraction engine (src/extract/engine.rs capture convention).

(binary_operator lhs: (identifier) @name operator: ["<-" "=" "<<-"] rhs: (function_definition)) @definition.function
(binary_operator lhs: (string (string_content) @name) operator: ["<-" "="] rhs: (function_definition)) @definition.function

; `mday <- day <- function(x)` names one function twice.
(binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: (binary_operator operator: ["<-" "="] rhs: (function_definition))) @definition.function
; A function that another one wraps: `load <- memoise(function(path) ..)`.
(program (binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: (call function: [(identifier) (namespace_operator)]
    arguments: (arguments . (argument !name value: (function_definition))))) @definition.function)
; Classes of R6, reference classes, S4, S7 and ggproto with their methods and parents.
(binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: (call function: [(identifier) @_class (namespace_operator rhs: (identifier) @_class)])
  (#any-of? @_class "R6Class" "setRefClass" "setClass" "new_class" "ggproto")) @definition.class
([(program (call
    function: (identifier) @_class
    arguments: (arguments . (argument value: (string (string_content) @name)))) @definition.class)
  (braced_expression (call
    function: (identifier) @_class
    arguments: (arguments . (argument value: (string (string_content) @name)))) @definition.class)]
  (#any-of? @_class "setClass" "setRefClass"))
(arguments (argument
  name: (identifier) @_section
  value: (call
    function: (identifier) @_list
    arguments: (arguments (argument
      name: (identifier) @name
      value: (function_definition)) @definition.method)))
  (#any-of? @_section "public" "private" "active" "methods")
  (#eq? @_list "list"))
(call
  function: [(identifier) @_class (namespace_operator rhs: (identifier) @_class)]
  arguments: (arguments (argument
    name: (identifier) @name
    value: (function_definition)) @definition.method)
  (#eq? @_class "ggproto"))
(call
  function: [(identifier) @_class (namespace_operator rhs: (identifier) @_class)]
  arguments: (arguments (argument
    name: (identifier) @_parent
    value: [(identifier) @name
      (namespace_operator rhs: (identifier) @name)
      (string (string_content) @name)
      (call function: (identifier) @_c
        arguments: (arguments (argument value: (string (string_content) @name))))]) @reference.inherit)
  (#any-of? @_class "R6Class" "setRefClass" "setClass" "new_class")
  (#any-of? @_parent "inherit" "contains" "parent"))
(call
  function: [(identifier) @_class (namespace_operator rhs: (identifier) @_class)]
  arguments: (arguments . (argument) . (comma) . (argument !name value: (identifier) @name) @reference.inherit)
  (#eq? @_class "ggproto"))
; S4 generics and methods, S7 methods `method(speak, Dog) <- function(x)`.
(call
  function: (identifier) @_s4
  arguments: (arguments
    . (argument value: (string (string_content) @name))
    (argument value: (function_definition)))
  (#any-of? @_s4 "setGeneric" "setMethod" "setReplaceMethod" "setValidity")) @definition.function
(binary_operator
  lhs: (call
    function: (identifier) @_method
    arguments: (arguments . (argument value: (identifier) @name)))
  rhs: (function_definition)
  (#eq? @_method "method")) @definition.function

(call
  function: (identifier) @_source
  arguments: (arguments . (argument value: (string (string_content) @import.path)))
  (#any-of? @_source "source" "sys.source")) @import
(call
  function: (identifier) @_library
  arguments: (arguments . (argument value: [(identifier) (string (string_content))] @import.path))
  (#any-of? @_library "library" "require" "requireNamespace")) @import

(call function: (identifier) @name) @reference.call
; `a %||% b` calls `%||%`.
(binary_operator operator: "special" @name) @reference.call
(call function: (namespace_operator lhs: (identifier) @qualifier rhs: (identifier) @name)) @reference.call
; `self$load()`, `Person$new("a")`
(call function: (extract_operator lhs: (_) @qualifier rhs: (identifier) @name)) @reference.call
; A function or class by its name: `new("Account")`, `UseMethod("format")`, `do.call("load", args)`.
(call
  function: (identifier) @_by_name
  arguments: (arguments . (argument value: (string (string_content) @name)))
  (#any-of? @_by_name "new" "UseMethod" "standardGeneric" "do.call" "match.fun")) @reference.call
(binary_operator lhs: (identifier) @binding.name
  rhs: (call function: (extract_operator lhs: (identifier) @binding.type rhs: (identifier) @_new))
  (#eq? @_new "new")) @binding
(binary_operator lhs: (identifier) @binding.name
  rhs: (call
    function: (identifier) @_new
    arguments: (arguments . (argument value: (string (string_content) @binding.type))))
  (#eq? @_new "new")) @binding
; Functions passed by name: `lapply(xs, helper)`, `do.call(helper, args)`.
(arguments (argument value: (identifier) @name) @reference.value)

(call
  function: (identifier) @_getenv
  arguments: (arguments . (argument value: (string (string_content) @env.name)))
  (#eq? @_getenv "Sys.getenv")) @env

; `mday <- day`, another name of a function or value.
(program (binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: (identifier)) @definition.constant)
; Constants of a file: a literal, `c(..)`, `list(..)` or a name in capitals (`LIMIT <- 5`).
(program (binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: [(float) (integer) (complex) (string) (true) (false) (unary_operator)]) @definition.constant)
(program (binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: (call function: (identifier) @_build)) @definition.constant
  (#any-of? @_build "c" "list"))
(program (binary_operator lhs: (identifier) @name operator: ["<-" "="]
  rhs: [(call) (binary_operator) (subset) (subset2) (extract_operator)]) @definition.constant
  (#match? @name "^[A-Z][A-Z0-9_.]+$"))
