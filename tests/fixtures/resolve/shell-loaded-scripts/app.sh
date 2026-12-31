#!/usr/bin/env bash
_say() { printf '%s\n' "$1"; } #@say
_twice() { _say "$1"; _say "$1"; } #@twice
clean_up() { rm -rf "$1"; } #@clean
info() { _say "$1"; } #@info
run_plugin() {
  . "$1"
  "$2"
}
guard() {
  trap 'clean_up "$work"; exit 1' INT # = clean
}
library() {
  read_options() { _twice "$1"; } #@options
}
main() {
  library
  read_options "$@" # = options
  run_plugin "$1" "$2"
}
guard
main "$@"
