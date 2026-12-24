//! Code in the markup of Vue, Svelte and Astro components uses the script of the component, and
//! names that the markup declares itself hide it.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

/// `path:line` of every use of a symbol, also the further ones on a line.
fn uses(root: &Path, target: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["show", target, "-C"])
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{target}: {output:?}");
    let mut path = String::new();
    let mut found = Vec::new();
    for line in String::from_utf8(output.stdout)?.lines() {
        let Some(place) = line.trim_start().strip_prefix("< ").and_then(|line| {
            line.split(' ')
                .find(|word| word.contains(':') && !word.contains("::"))
        }) else {
            continue;
        };
        let (file, lines) = place.rsplit_once(':').unwrap_or((place, ""));
        if !file.is_empty() {
            file.clone_into(&mut path);
        }
        found.extend(lines.split(',').map(|line| format!("{path}:{line}")));
    }
    found.sort();
    found.dedup();
    Ok(found)
}

#[test]
fn markup_uses_the_script_and_hides_it_with_its_own_names() -> TestResult {
    let root = support::exclusive_dir("component-markup")?;
    let files = [
        (
            "lib.ts",
            "export function format(v: string) { return v }\nexport function save() {}\nexport const limit = 3\n",
        ),
        (
            "Form.vue",
            "<script setup lang=\"ts\">\nimport { format, save, limit } from './lib'\nconst items = [1]\n</script>\n<template>\n  <!-- <p @click=\"save\">{{ format(1) }}</p> -->\n  <p :title=\"format('é')\" @click=\"save\">é {{ limit }}</p>\n  <li v-for=\"save in items\" :key=\"save.id\" @click=\"format(save)\">{{ save }}</li>\n  <my-list v-slot=\"{ format, row: limit }\">{{ format(limit) }}</my-list>\n  <p @click=\"items.pop(); format(1)\">{{ '{{' }}</p>\n</template>\n",
        ),
        (
            "Form.svelte",
            "<script lang=\"ts\">\n  import { format, save, limit } from './lib'\n  let items = $state([1])\n</script>\n<!-- {save()} -->\n<p title={format('é')} onclick={save}>é {items}{format('b')}</p>\n{#each items as save, limit (save.id)}<p>{save.id}{limit}{format(save)}</p>{/each}\n{#snippet row(format)}<b>{format(1)}</b>{/snippet}\n{#await items then { limit }}{limit}{/await}{@render row(limit)}\n<List let:save><p>{save}</p></List>\n",
        ),
        (
            "Page.astro",
            "---\nimport { format, save, limit } from './lib'\nconst items = [1]\n---\n<!-- {save()} -->\n<p {...limit} title={format('é')}>{/* save() */}é{format('b')}</p>\n{items.map((save) => <li>{save}{format(save)}</li>)}\n",
        ),
    ];
    for (path, content) in files {
        fs::write(root.join(path), content)?;
    }
    for (target, expected) in [
        (
            "lib.ts::format",
            &[
                "Form.svelte:6",
                "Form.svelte:7",
                "Form.vue:10",
                "Form.vue:7",
                "Form.vue:8",
                "Page.astro:6",
                "Page.astro:7",
            ][..],
        ),
        ("lib.ts::save", &["Form.svelte:6", "Form.vue:7"]),
        (
            "lib.ts::limit",
            &["Form.svelte:9", "Form.vue:7", "Page.astro:6"],
        ),
    ] {
        assert_eq!(uses(&root, target)?, expected, "{target}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
