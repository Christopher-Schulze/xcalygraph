#!/usr/bin/env bash
read_lines() { #@lines
  while read -r line; do
    on_line "$line" # = online1 online2
  done
}
