//! PHP names that the code writes out in full (`src/extract/php_values.rs`, `qualified`):
//! `\App\Row` means one class, whatever the file declares or imports.

use super::*;

impl<'a> Index<'a> {
    /// The declarations of `\App\Row`; of several applications in one tree those nearest to the
    /// file.
    pub(super) fn php_absolute(&self, file: u32, name: &str) -> Ids {
        let Some(path) = name.strip_prefix('\\') else {
            return Ids::new();
        };
        let (space, last) = path.rsplit_once('\\').unwrap_or(("", path));
        let Some(module) = self.modules.get(&format!("php:{space}")) else {
            return Ids::new();
        };
        let mut found = self.module_symbol(module, last, None);
        found.retain(|symbol| self.symbols[*symbol as usize].parent == NONE);
        self.retain_nearest(file, &mut found);
        found
    }

    /// Keeps the declarations whose path shares the most folders with the file, all of them if
    /// several do.
    pub(super) fn retain_nearest(&self, file: u32, found: &mut Ids) {
        if found.len() < 2 {
            return;
        }
        let path = self.input.files[file as usize].path.as_str();
        let shared = |symbol: u32| {
            let other = &self.input.files[self.symbols[symbol as usize].file as usize].path;
            path.split('/')
                .zip(other.split('/'))
                .take_while(|(one, other)| one == other)
                .count()
        };
        let most = found.iter().map(|&symbol| shared(symbol)).max();
        found.retain(|symbol| Some(shared(*symbol)) == most);
    }

    /// What a reference means whose namespace is written out: `Row` of `new \App\Row()`.
    pub(super) fn php_qualified(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let space = reference
            .qualifier
            .as_deref()
            .filter(|space| space.starts_with('\\') && space.ends_with('\\'))?;
        if self.file_type(file) != Some(FileType::Php) {
            return None;
        }
        let mut found = self.php_absolute(file, &format!("{space}{}", reference.name));
        found.retain(|symbol| {
            let kind = self.symbols[*symbol as usize].kind;
            match reference.kind {
                RefKind::Type | RefKind::Inherit | RefKind::Implement => kind.is_type(),
                RefKind::Call => kind.is_type() || kind.is_callable(),
                _ => true,
            }
        });
        Some(match found.as_slice() {
            [] => Outcome::External,
            &[only] => exact(only),
            _ => Outcome::Ambiguous,
        })
    }
}
