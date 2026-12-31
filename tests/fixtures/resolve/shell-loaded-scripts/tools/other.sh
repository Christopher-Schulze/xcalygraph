#!/usr/bin/env bash
on_line() { echo other; } #@decoy
main() {
  on_line x # = decoy
}
main
