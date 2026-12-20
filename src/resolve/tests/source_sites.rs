//! Source obligations independent of the rendered goldens. A declaration's physical
//! location distinguishes equal labels, including overloads in the same file.
use super::{Confidence, EdgeKind, Graph, NodeLocation, node_location};
use crate::domain::role::Role;
use Confidence::{Exact, Inferred};
use Declaration::{File, Symbol};
use EdgeKind::{Calls, Mentions, References, Runs, Tests};
use Role::{Doc, Manifest, Src, Test};
use std::io;

#[derive(Debug, Clone, Copy)]
enum Declaration {
    File(&'static str),
    Symbol(&'static str, u32, &'static str),
}

impl Declaration {
    fn locate(self, graph: &Graph) -> io::Result<NodeLocation<'_>> {
        let mut matches = (0..(graph.symbols.len() + graph.files.len()) as u32)
            .filter_map(|id| node_location(graph, id))
            .filter(|node| match self {
                File(path) => node.node_kind == "file" && node.path == path,
                Symbol(path, line, name) => {
                    node.path == path
                        && node.line == line
                        && graph
                            .symbols
                            .get(node.node as usize)
                            .is_some_and(|symbol| symbol.name.as_str() == name)
                }
            });
        let first = matches
            .next()
            .ok_or_else(|| io::Error::other(format!("missing {self:?}")))?;
        assert!(matches.next().is_none(), "ambiguous {self:?}");
        Ok(first)
    }
}

#[derive(Debug)]
struct Site {
    fixture: &'static str,
    owner: Declaration,
    role: Role,
    line: u32,
    relation: (EdgeKind, Confidence),
    target: Declaration,
    decoy: Declaration,
}

const SITES: &[Site] = &[
    Site {
        fixture: "bash-app",
        owner: File("test/version_test"),
        role: Src,
        line: 7,
        relation: (Calls, Exact),
        target: Symbol("lib.sh", 11, "tool_version"),
        decoy: Symbol("lib.sh", 4, "tool_parse"),
    },
    Site {
        fixture: "rust-crate",
        owner: Symbol("src/main.rs", 7, "main"),
        role: Src,
        line: 9,
        relation: (Calls, Exact),
        target: Symbol("src/store/mod.rs", 38, "load"),
        decoy: Symbol("src/store/mod.rs", 16, "open"),
    },
    Site {
        fixture: "go-app",
        owner: Symbol("internal/store/store_test.go", 5, "TestGet"),
        role: Test,
        line: 6,
        relation: (Tests, Exact),
        target: Symbol("internal/store/store.go", 22, "NewStore"),
        decoy: Symbol("internal/store/store.go", 38, "count"),
    },
    Site {
        fixture: "go-app",
        owner: Symbol("internal/store/store_test.go", 5, "TestGet"),
        role: Test,
        line: 7,
        relation: (Tests, Exact),
        target: Symbol("internal/store/store.go", 30, "Get"),
        decoy: Symbol("internal/store/store.go", 11, "Get"),
    },
    Site {
        fixture: "ts-app",
        owner: Symbol("src/service.ts", 15, "makeService"),
        role: Src,
        line: 18,
        relation: (Calls, Exact),
        target: Symbol("src/store/repo.ts", 12, "get"),
        decoy: Symbol("src/store/repo.ts", 3, "get"),
    },
    Site {
        fixture: "ts-app",
        owner: Symbol("lib/app.js", 10, "render"),
        role: Src,
        line: 12,
        relation: (Calls, Exact),
        target: Symbol("lib/util.js", 1, "trim"),
        decoy: Symbol("lib/format.js", 4, "format"),
    },
    Site {
        fixture: "python-app",
        owner: Symbol("app/models.py", 37, "save"),
        role: Src,
        line: 38,
        relation: (Calls, Exact),
        target: Symbol("app/models.py", 32, "save"),
        decoy: Symbol("app/models.py", 37, "save"),
    },
    Site {
        fixture: "python-app",
        owner: Symbol("app/service.py", 15, "run"),
        role: Src,
        line: 16,
        relation: (Calls, Exact),
        target: Symbol("app/store/db.py", 11, "query"),
        decoy: Symbol("app/store/db.py", 15, "connect"),
    },
    Site {
        fixture: "c-app",
        owner: Symbol("tests/test_store.c", 3, "test_put"),
        role: Test,
        line: 6,
        relation: (Tests, Exact),
        target: Symbol("src/store.c", 13, "store_put"),
        decoy: Symbol("src/store.c", 8, "store_open"),
    },
    Site {
        fixture: "cpp-app",
        owner: Symbol("src/main.cpp", 10, "main"),
        role: Src,
        line: 12,
        relation: (Calls, Exact),
        target: Symbol("src/repository.cpp", 15, "put"),
        decoy: Symbol("src/repository.cpp", 9, "put"),
    },
    Site {
        fixture: "react-app",
        owner: Symbol("src/components/button.tsx", 6, "Button"),
        role: Src,
        line: 7,
        relation: (Calls, Exact),
        target: Symbol("src/context/theme.tsx", 10, "useTheme"),
        decoy: Symbol("src/hooks/use-counter.ts", 3, "useCounter"),
    },
    Site {
        fixture: "nextjs-app",
        owner: Symbol("src/app/api/products/route.ts", 3, "GET"),
        role: Src,
        line: 4,
        relation: (Calls, Exact),
        target: Symbol("src/lib/products.ts", 10, "listProducts"),
        decoy: Symbol("src/lib/products.ts", 14, "createProduct"),
    },
    Site {
        fixture: "nextjs-app",
        owner: Symbol("src/app/api/products/route.ts", 7, "POST"),
        role: Src,
        line: 8,
        relation: (Calls, Exact),
        target: Symbol("src/lib/products.ts", 14, "createProduct"),
        decoy: Symbol("src/lib/products.ts", 10, "listProducts"),
    },
    Site {
        fixture: "tasks-app",
        owner: Symbol("package.json", 5, "ci"),
        role: Manifest,
        line: 5,
        relation: (Runs, Exact),
        target: Symbol("package.json", 4, "lint"),
        decoy: Symbol("Makefile", 4, "gen"),
    },
    Site {
        fixture: "docs-app",
        owner: Symbol("docs/guide.md", 5, "Guide"),
        role: Doc,
        line: 7,
        relation: (References, Exact),
        target: Symbol("docs/setup.md", 3, "Install"),
        decoy: Symbol("docs/setup.md", 1, "Setup"),
    },
    Site {
        fixture: "css-selectors",
        owner: File("shop/page.html"),
        role: Doc,
        line: 1,
        relation: (Mentions, Inferred),
        target: Symbol("shop/styles.css", 2, ".card"),
        decoy: Symbol("src/styles.css", 2, ".card"),
    },
    Site {
        fixture: "css-selectors",
        owner: File("shop/styles.css"),
        role: Doc,
        line: 1,
        relation: (References, Exact),
        target: File("shop/base.css"),
        decoy: File("src/base.css"),
    },
];

pub(super) fn check(fixture: &str, graph: &Graph) -> io::Result<usize> {
    let mut checked = 0;
    for site in SITES.iter().filter(|site| site.fixture == fixture) {
        let owner = site.owner.locate(graph)?;
        let source = owner.node;
        let target = site.target.locate(graph)?.node;
        let decoy = site.decoy.locate(graph)?.node;
        assert_ne!(target, decoy, "{site:?}");
        assert_eq!(graph.files[owner.file as usize].role, site.role, "{site:?}");
        let mut found = 0;
        for edge in &graph.edges {
            if edge.line != site.line || edge.source != source {
                continue;
            }
            assert_ne!(edge.target, decoy, "forbidden {edge:?} at {site:?}");
            if edge.target == target {
                assert_eq!((edge.kind, edge.confidence), site.relation, "{site:?}");
                found += 1;
            }
        }
        assert_eq!(found, 1, "{site:?}");
        checked += 1;
    }
    Ok(checked)
}
