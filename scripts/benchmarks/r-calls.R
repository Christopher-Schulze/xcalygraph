# Calls of an R package by the functions of its evaluated sources: R parses the files and keeps for
# each function the place it was written at.
# Usage: Rscript r-calls.R ROOT CALLS METHODS
#   Names that the enclosing functions bind and calls of other packages are left out.
#   `self$load()` and `super$load()` name a method of the R6 class that holds the line.
# Used by measure-r-oracle.sh.
options(keep.source = TRUE)
args <- commandArgs(trailingOnly = TRUE)
root <- normalizePath(args[[1]])
relative <- function(path) substring(path, nchar(root) + 2)
sources <- function(folder) {
  list.files(file.path(root, folder), "[.][rR]$", recursive = TRUE, full.names = TRUE)
}
description <- read.dcf(file.path(root, "DESCRIPTION"))
package <- description[1, "Package"]
files <- sources("R")
if ("Collate" %in% colnames(description)) {
  order <- scan(text = description[1, "Collate"], what = "", quiet = TRUE)
  files <- c(file.path(root, "R", order), setdiff(files, file.path(root, "R", order)))
}

# Expressions that need a missing package fail alone.
evaluate <- function(files, where) {
  for (file in files[file.exists(files)]) {
    parsed <- tryCatch(parse(file), error = function(e) NULL)
    for (expression in as.list(parsed)) {
      try(suppressWarnings(suppressMessages(eval(expression, where))), silent = TRUE)
    }
  }
}
namespace <- new.env(parent = globalenv())
sink(nullfile())
evaluate(files, namespace)
sink()

place <- function(value) {
  reference <- attr(value, "srcref")
  if (!is.function(value) || is.null(reference)) return(NULL)
  file <- normalizePath(attr(reference, "srcfile")$filename, mustWork = FALSE)
  if (!startsWith(file, root)) return(NULL)
  list(file = relative(file), line = reference[[1]], last = reference[[3]])
}
targets <- Filter(Negate(is.null), sapply(ls(namespace, all.names = TRUE), function(name) {
  place(get(name, envir = namespace))
}, simplify = FALSE))

# The class of R6 whose methods hold a line, and the place of a method in it or above it.
generators <- Filter(function(name) inherits(get(name, envir = namespace), "R6ClassGenerator"),
                     ls(namespace, all.names = TRUE))
members <- sapply(generators, function(name) {
  generator <- get(name, envir = namespace)
  Filter(Negate(is.null), lapply(c(generator$public_methods, generator$private_methods, generator$active), place))
}, simplify = FALSE)
class_at <- function(file, line) {
  for (name in generators) for (member in members[[name]]) {
    if (member$file == file && member$line <= line && line <= member$last) return(name)
  }
  NULL
}
above <- function(name) {
  parent <- tryCatch(as.character(get(name, envir = namespace)$inherit), error = function(e) character())
  if (length(parent) == 1 && parent %in% generators) parent else NULL
}
member_of <- function(name, member) {
  while (!is.null(name)) {
    if (!is.null(members[[name]][[member]])) return(members[[name]][[member]])
    name <- above(name)
  }
  NULL
}
class_lines <- list()
for (file in files) {
  lines <- readLines(file, warn = FALSE)
  for (name in generators) {
    at <- grep(paste0("^\\s*", name, "\\s*(<-|=)"), lines)
    if (length(at)) class_lines[[name]] <- list(file = relative(file), line = at[[1]], last = at[[1]])
  }
}

rows <- character()
add <- function(file, line, target, name) {
  if (is.null(target)) return()
  rows <<- c(rows, paste("call", relative(file), line, target$file, target$line, target$last, name, sep = "\t"))
}
for (file in c(files, sources("tests"), sources("vignettes"), sources("inst"))) {
  parsed <- tryCatch(parse(file, keep.source = TRUE), error = function(e) NULL)
  data <- if (is.null(parsed)) NULL else getParseData(parsed)
  if (is.null(data) || nrow(data) == 0) next
  parent <- setNames(data$parent, data$id)
  children <- split(seq_len(nrow(data)), data$parent)
  tokens <- data$token
  enclosing <- function(id) {
    found <- character()
    id <- parent[[as.character(id)]]
    while (id > 0) {
      rows <- children[[as.character(id)]]
      if (any(tokens[rows] %in% c("FUNCTION", "'\\\\'"))) found <- c(found, as.character(id))
      id <- if (is.na(parent[as.character(id)])) 0 else parent[[as.character(id)]]
    }
    found
  }
  bound <- list()
  bind <- function(scope, name) {
    scope <- if (length(scope)) scope[[1]] else "file"
    bound[[scope]] <<- c(bound[[scope]], name)
  }
  for (row in which(tokens == "SYMBOL_FORMALS")) bind(as.character(data$parent[row]), data$text[row])
  for (row in which(tokens %in% c("LEFT_ASSIGN", "EQ_ASSIGN"))) {
    left <- children[[as.character(data$parent[row])]]
    left <- left[data$line1[left] < data$line1[row] | data$line1[left] == data$line1[row] & data$col1[left] < data$col1[row]]
    for (part in left) {
      inner <- if (tokens[part] == "expr") children[[as.character(data$id[part])]] else part
      if (length(inner) == 1 && tokens[inner] %in% c("SYMBOL", "STR_CONST")) {
        bind(enclosing(data$id[row]), gsub("[\"'`]", "", data$text[inner]))
      }
    }
  }
  test <- !startsWith(relative(file), "R/")
  for (row in which(tokens == "SYMBOL_FUNCTION_CALL")) {
    name <- gsub("`", "", data$text[row])
    siblings <- children[[as.character(data$parent[row])]]
    if (any(tokens[siblings] == "'$'")) {
      line <- data$line1[row]
      receiver <- children[[as.character(data$id[siblings[[1]]])]]
      receiver <- if (length(receiver) == 1) data$text[receiver] else ""
      class <- class_at(relative(file), line)
      if (receiver %in% c("self", "private") && !is.null(class)) {
        add(file, line, member_of(class, name), name)
      } else if (receiver == "super" && !is.null(class) && !is.null(above(class))) {
        add(file, line, member_of(above(class), name), name)
      } else if (name == "new" && receiver %in% generators) {
        add(file, line, class_lines[[receiver]], receiver)
      }
      next
    }
    if (any(tokens[siblings] == "'@'")) next
    owner <- data$text[siblings[tokens[siblings] == "SYMBOL_PACKAGE"]]
    if (length(owner) && owner != package) next
    scopes <- enclosing(data$id[row])
    if (!length(owner) && any(name == unlist(bound[scopes]))) next
    if (!length(owner) && test && any(name == bound[["file"]])) next
    # `day(x) <- 5` calls `day<-`.
    call <- parent[[as.character(data$parent[row])]]
    around <- children[[as.character(parent[[as.character(call)]])]]
    if (length(around) == 3 && data$id[around[[1]]] == call && tokens[around[[2]]] == "LEFT_ASSIGN") {
      name <- paste0(name, "<-")
    }
    add(file, data$line1[row], targets[[name]], name)
  }
}
writeLines(sort(unique(rows)), args[[2]])
file.create(args[[3]])
