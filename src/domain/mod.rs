//! Pure model and algorithms; no IO.

#[cfg(any(feature = "lang-c", feature = "lang-cpp", feature = "lang-objc"))]
pub mod c_parameters;
pub mod corpus;
pub mod dotnet_text;
pub mod encoding;
pub mod facts;
pub mod filetype;
pub mod go_text;
pub mod graph;
pub mod hash;
pub mod history;
pub mod name;
pub mod places;
pub mod python_values;
pub mod role;
pub mod rust_text;
pub mod search;
pub mod type_text;
pub mod typescript_text;
