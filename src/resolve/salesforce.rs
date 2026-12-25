//! Objects, fields and scripts that the metadata of a Salesforce project describes, and what other
//! files name of its classes: components, flows, permission sets, records of metadata types.

use super::*;

#[derive(Default)]
pub(super) struct Salesforce {
    /// Files per lower-case object; packages can extend an object of another one.
    objects: HashMap<String, Ids>,
    /// Per `object.field`.
    fields: HashMap<String, Field>,
    /// The object of `(SELECT Id FROM Lines__r)` and its field that looks up the other one, per
    /// `object.relationship`.
    children: HashMap<String, (String, String)>,
    /// DataWeave scripts.
    scripts: HashMap<String, Ids>,
}

#[derive(Default)]
struct Field {
    files: Ids,
    kind: String,
    object: String,
}

impl Salesforce {
    /// `shelf__c`, or `shelf__c/lines__r` for the rows of a relationship.
    pub(super) fn object_named(&self, path: &str) -> String {
        let mut names = path.split('/');
        let mut object = names.next().unwrap_or_default().to_owned();
        for name in names {
            let relationship = name.strip_suffix("__r").unwrap_or(name);
            object = match self.children.get(&format!("{object}.{relationship}")) {
                Some((child, _)) => child.clone(),
                // `WHERE Id IN (SELECT Shelf__c FROM Line__c)`
                None => name.to_owned(),
            };
        }
        object
    }

    pub(super) fn object(&self, name: &str) -> Option<&Ids> {
        self.objects.get(name)
    }

    pub(super) fn script(&self, name: &str) -> Option<&Ids> {
        self.scripts.get(name)
    }

    /// `state__c`, `shelf__r.state__c` of an object; `shelf__r` is the field `shelf__c`.
    pub(super) fn field(&self, object: &str, path: &str) -> Option<&Ids> {
        let (mut object, mut path) = (object.to_owned(), path);
        while let Some((name, rest)) = path.split_once('.') {
            // A query can write the name of its own object in front.
            if name != object {
                object = self.parent(&object, name)?;
            }
            path = rest;
        }
        let field = match path.strip_suffix("__r") {
            Some(name) => self.fields.get(&format!("{object}.{name}__c")).or_else(|| {
                // `shelf.Lines__r` reads the lines by their field `Shelf__c`.
                let (child, field) = self.children.get(&format!("{object}.{name}"))?;
                self.fields.get(&format!("{child}.{field}"))
            }),
            None => self.fields.get(&format!("{object}.{path}")),
        };
        Some(&field?.files)
    }

    /// The object that a relationship leads to.
    pub(super) fn parent(&self, object: &str, name: &str) -> Option<String> {
        if let Some(name) = name.strip_suffix("__r") {
            let field = self.fields.get(&format!("{object}.{name}__c"))?;
            return (!field.object.is_empty()).then(|| field.object.clone());
        }
        match name {
            "owner" | "createdby" | "lastmodifiedby" => Some("user".to_owned()),
            "parent" => Some(object.to_owned()),
            "account" | "contact" | "case" | "opportunity" | "lead" | "campaign" | "profile"
            | "recordtype" | "user" => Some(name.to_owned()),
            _ => None,
        }
    }

    /// The rows of a relationship.
    pub(super) fn rows(&self, object: &str, name: &str) -> Option<String> {
        let name = name.strip_suffix("__r")?;
        let (child, _) = self.children.get(&format!("{object}.{name}"))?;
        Some(child.clone())
    }

    /// The type of the value of a field.
    pub(super) fn value(&self, object: &str, name: &str) -> Option<&'static str> {
        let Some(field) = self.fields.get(&format!("{object}.{name}")) else {
            return match name {
                "id" | "ownerid" | "parentid" | "recordtypeid" | "accountid" | "contactid"
                | "createdbyid" | "lastmodifiedbyid" => Some("id"),
                "name" | "developername" | "label" | "masterlabel" => Some("string"),
                "createddate" | "lastmodifieddate" | "systemmodstamp" => Some("datetime"),
                "isdeleted" => Some("boolean"),
                _ => None,
            };
        };
        Some(match field.kind.as_str() {
            "checkbox" => "boolean",
            "number" | "currency" | "percent" => "decimal",
            "date" => "date",
            "datetime" => "datetime",
            "time" => "time",
            "lookup" | "masterdetail" | "hierarchy" => "id",
            "text"
            | "textarea"
            | "longtextarea"
            | "html"
            | "email"
            | "phone"
            | "url"
            | "picklist"
            | "multiselectpicklist"
            | "autonumber"
            | "encryptedtext"
            | "metadatarelationship" => "string",
            _ => return None,
        })
    }
}

impl Index<'_> {
    pub(super) fn read_salesforce(&self) -> Salesforce {
        let mut salesforce = Salesforce::default();
        for (at, file) in self.input.files.iter().enumerate() {
            let path = file.path.as_str();
            let mut parts = path.rsplit('/');
            let name = parts.next().unwrap_or_default();
            if let Some(name) = name.strip_suffix(".object-meta.xml") {
                salesforce
                    .objects
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .push(at as u32);
            } else if let Some(name) = name.strip_suffix(".field-meta.xml") {
                let object = parts.nth(1).unwrap_or_default();
                self.read_field(at as u32, object, name, &mut salesforce);
            } else if let Some(name) = name.strip_suffix(".dwl") {
                salesforce
                    .scripts
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .push(at as u32);
            }
        }
        salesforce
    }

    fn read_field(&self, file: u32, object: &str, name: &str, salesforce: &mut Salesforce) {
        let (object, name) = (object.to_ascii_lowercase(), name.to_ascii_lowercase());
        let line = self
            .facts(file)
            .and_then(|facts| facts.source_identity(SourceIdentityKind::ApexDeclarations, 0))
            .unwrap_or_default();
        let mut parts = line.split('\t').skip(1);
        let [kind, parent, rows] =
            std::array::from_fn(|_| parts.next().unwrap_or_default().to_owned());
        if !parent.is_empty() && !rows.is_empty() {
            salesforce
                .children
                .insert(format!("{parent}.{rows}"), (object.clone(), name.clone()));
        }
        let field = salesforce
            .fields
            .entry(format!("{object}.{name}"))
            .or_default();
        field.files.push(file);
        field.kind = kind;
        field.object = parent;
    }

    /// Descriptions as targets: one is exact, those of several packages are possible.
    pub(super) fn described(&self, files: &[u32]) -> Option<Outcome> {
        let node = |file: &u32| self.symbols.len() as u32 + file;
        match files {
            [] => None,
            [only] => Some(exact(node(only))),
            several if several.len() <= 4 => Some(Outcome::Targets(
                several
                    .iter()
                    .map(|file| (node(file), Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            )),
            _ => Some(Outcome::Ambiguous),
        }
    }

    /// What a name in the metadata or the markup means (`src/extract/salesforce.rs`).
    pub(super) fn salesforce_name(&self, file: u32, form: &str, name: &str) -> Outcome {
        let low = name.to_ascii_lowercase();
        // `ns__Shop` is a class of the namespace of a package.
        let class = || {
            self.apex_class(file, &low).or_else(|| {
                let (_, name) = low.split_once("__")?;
                self.apex_class(file, name)
            })
        };
        let found = match form {
            "class" => class().map(exact),
            "invocable" => {
                class().map(|class| self.apex_invocable(class).map_or(exact(class), exact))
            }
            // The text of a record can equal the name of a class by chance.
            "value" => class().map(|class| {
                Outcome::Targets(
                    vec![(class, Confidence::Inferred)].into(),
                    Confidence::Inferred,
                )
            }),
            "record" => self
                .salesforce()
                .object(&format!("{low}__mdt"))
                .and_then(|files| self.described(files)),
            _ => self
                .salesforce()
                .object(&low)
                .and_then(|files| self.described(files)),
        };
        found.unwrap_or(Outcome::External)
    }

    /// `@salesforce/apex/Shop.open`: the method that a component calls.
    pub(super) fn component_import(&self, file: u32, spec: &str) -> Option<Target> {
        let path = spec.strip_prefix("@salesforce/apex/")?.to_ascii_lowercase();
        let mut parts = path.rsplit('.');
        let (method, class) = (parts.next()?, parts.next()?);
        let method = self.apex_method(self.apex_class_at(file, class)?, method)?;
        Some(Target::Symbols(std::iter::once(method).collect()))
    }

    /// `@salesforce/schema/Shelf__c.State__c` names an object or its field.
    pub(super) fn component_schema(&self, spec: &str) -> Option<u32> {
        let path = spec
            .strip_prefix("@salesforce/schema/")?
            .to_ascii_lowercase();
        let salesforce = self.salesforce();
        let (object, field) = path.split_once('.').unwrap_or((&path, ""));
        let files = salesforce
            .field(object, field)
            .or_else(|| salesforce.object(object))?;
        match files.as_slice() {
            [only] => Some(*only),
            _ => None,
        }
    }

    /// `c/shelf` is the component `lwc/shelf/shelf.js` of the project.
    pub(super) fn component_module(&self, file: u32, spec: &str) -> Option<u32> {
        let name = spec.strip_prefix("c/")?;
        let path = self.input.files[file as usize].path.as_str();
        // Other projects use such a path for their own purpose.
        let root = match path.rsplit_once("/lwc/") {
            Some((root, _)) => format!("{root}/"),
            None => path.starts_with("lwc/").then(String::new)?,
        };
        ["js", "ts"].iter().find_map(|ending| {
            let own = format!("{root}lwc/{name}/{name}.{ending}");
            if let Some(&found) = self.path_index.get(own.as_str()) {
                return Some(found);
            }
            let end = format!("/lwc/{name}/{name}.{ending}");
            let mut found = self
                .name_index
                .get(format!("{name}.{ending}").as_str())?
                .iter()
                .filter(|&&file| self.input.files[file as usize].path.ends_with(&end));
            let only = found.next()?;
            found.next().is_none().then_some(*only)
        })
    }
}
