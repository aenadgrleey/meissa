use meissa_schema::{build, rust};

fn main() {
    build("schema.rs", rust::rows);
    build("journal.rs", rust::journal);
}
