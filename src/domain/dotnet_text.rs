//! What names mean in .NET code by custom.

/// Functions whose only type argument is the type of their result by the custom of .NET:
/// `provider.GetRequiredService<IStore>()`.
pub fn gives_its_type(name: &str) -> bool {
    ["Get", "Resolve", "Require", "Create"]
        .iter()
        .any(|verb| name.starts_with(verb))
}
