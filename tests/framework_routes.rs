//! A written path leads to the file-based route that answers it, in its own application only.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

fn answer(root: &Path, command: &str, target: &str) -> Result<String, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args([command, target, "-C"])
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{target}: {output:?}");
    Ok(String::from_utf8(output.stdout)?)
}

/// Names of the lines `< NAME place`, with the `?` of an inferred one.
fn users(root: &Path, route: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut found: Vec<String> = answer(root, "show", route)?
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("< "))
        .map(|line| {
            let name = line.split(' ').next().unwrap_or_default();
            let inferred = if line.ends_with('?') { "?" } else { "" };
            format!("{name}{inferred}")
        })
        .collect();
    found.sort();
    Ok(found)
}

fn write(root: &Path, files: &[(&str, &str)]) -> TestResult {
    for (path, content) in files {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
    }
    Ok(())
}

const PAGE: &str = "export default function Page() { return null }\n";

#[test]
fn a_path_reaches_the_route_that_answers_it() -> TestResult {
    let root = support::exclusive_dir("framework-routes")?;
    let route = "export async function GET() { return list() }\nexport async function POST() { return add() }\nfunction list() {}\nfunction add() {}\n";
    write(
        &root,
        &[
            ("apps/web/app/api/posts/route.ts", route),
            (
                "apps/web/app/api/posts/[id]/route.ts",
                "export async function DELETE() {}\nexport async function GET() {}\n",
            ),
            ("apps/web/app/posts/new/page.tsx", PAGE),
            ("apps/web/app/posts/[id]/page.tsx", PAGE),
            ("apps/web/app/[...slug]/page.tsx", PAGE),
            // The same paths in another application and one with a language.
            ("apps/admin/app/api/posts/route.ts", route),
            ("apps/intl/app/[locale]/page.tsx", PAGE),
            ("apps/intl/app/[locale]/login/page.tsx", PAGE),
            (
                "apps/intl/components/enter.tsx",
                "export const Enter = () => <a href=\"/login\">in</a>\nexport const German = () => <a href=\"/de/login\">in</a>\n",
            ),
            (
                "apps/web/components/posts.tsx",
                "export async function listPosts() { return fetch('/api/posts') }\n\
                 export async function addPost(body) { return fetch(\"/api/posts\", { method: \"POST\", body }) }\n\
                 export async function removePost(id) { return fetch(`/api/posts/${id}?hard=1`, { method: 'DELETE' }) }\n\
                 export async function replacePost(id) { return fetch(`/api/posts/${id}`, { method: 'PUT' }) }\n\
                 export async function anyMethod(method) { return fetch('/api/posts', { method }) }\n\
                 export const byClient = () => client.get('/api/posts')\n\
                 export const create = () => <Link href=\"/posts/new\">new</Link>\n\
                 export const open = (id) => router.push(`/posts/${id}`)\n\
                 export const picture = () => <img src=\"/posts/new.png\" />\n\
                 // fetch('/api/posts')\n\
                 export const words = ['/imprint', 'x']\n",
            ),
        ],
    )?;
    for (route, expected) in [
        (
            "apps/web/app/api/posts/route.ts::GET",
            &["GET", "byClient?", "listPosts"][..],
        ),
        (
            "apps/web/app/api/posts/route.ts::POST",
            &["POST", "addPost"],
        ),
        (
            "apps/web/app/api/posts/[id]/route.ts::DELETE",
            &["DELETE", "removePost"],
        ),
        ("apps/web/app/api/posts/[id]/route.ts::GET", &["GET"]),
        ("page /posts/new", &["create"]),
        ("page /posts/[id]", &["open"]),
        ("page /[...slug]", &[]),
        ("apps/admin/app/api/posts/route.ts::POST", &["POST"]),
        ("page /[locale]", &[]),
        ("page /[locale]/login", &["Enter", "German"]),
    ] {
        assert_eq!(users(&root, route)?, expected, "{route}");
    }
    let impact = answer(
        &root,
        "impact",
        "apps/web/app/api/posts/[id]/route.ts::DELETE",
    )?;
    assert!(impact.contains("removePost"), "{impact}");

    // The route moves, the request stays: the relation follows the folder.
    fs::rename(
        root.join("apps/web/app/api/posts"),
        root.join("apps/web/app/api/articles"),
    )?;
    let moved = users(&root, "apps/web/app/api/articles/route.ts::POST")?;
    assert_eq!(moved, ["POST"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// What `configure(options)` gives out depends on the options and their members.
#[test]
fn hooks_taken_out_of_a_value_depend_on_what_made_it() -> TestResult {
    let root = support::exclusive_dir("framework-hooks")?;
    write(
        &root,
        &[(
            "auth.ts",
            "import { configure } from 'some-auth'\nconst register = (data) => send(data)\nconst options = {\n  registerFn: async (data) => {\n    return register(data)\n  },\n}\n\
             export const { useUser, useRegister } =\n  configure(options)\nexport const unrelated = 1\nexport function form() { return useRegister() }\n",
        )],
    )?;
    let impact = answer(&root, "impact", "auth.ts::options.registerFn")?;
    for name in ["options", "useRegister", "useUser", "form"] {
        assert!(impact.contains(name), "{name}: {impact}");
    }
    assert!(!impact.contains("unrelated"), "{impact}");
    fs::remove_dir_all(root)?;
    Ok(())
}
