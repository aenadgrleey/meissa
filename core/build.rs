use meissa_schema::{build, rust};

fn main() {
    build("schema.rs", rust::requests);
}
