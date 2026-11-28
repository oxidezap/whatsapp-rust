#![forbid(unsafe_code)]

use crate::emit_owned::{Emitter, Module};
use crate::schema::Schema;
use std::io::{self, BufWriter, Write};
use std::path::Path;

impl Module {
    fn render(
        self,
        emitter: &Emitter<'_>,
        inline_view_helpers: bool,
        out: &mut impl Write,
    ) -> io::Result<()> {
        out.write_all(
            b"#[allow(unused_imports)] use crate::protobuf::Message as _;\n\
              #[allow(unused_imports)] use crate::protobuf::{MessageView as _,ViewEncode as _};\n",
        )?;
        for item in self.items {
            out.write_all(item.source(emitter, inline_view_helpers).as_bytes())?;
        }
        for (name, child) in self.children {
            writeln!(out, "pub mod {name} {{")?;
            child.render(emitter, inline_view_helpers, out)?;
            out.write_all(b"}\n")?;
        }
        Ok(())
    }
}

pub fn write_whatsapp(
    schema: &Schema,
    base: &str,
    path: &Path,
    inline_view_helpers: bool,
) -> io::Result<()> {
    let mut out = BufWriter::new(std::fs::File::create(path)?);
    let emitter = Emitter::new(schema, base);
    emitter
        .modules(true)
        .render(&emitter, inline_view_helpers, &mut out)?;
    out.flush()
}

#[cfg(test)]
pub fn generate_raw(schema: &Schema, base: &str) -> String {
    generate_raw_models(schema, base, true)
}

#[allow(dead_code)]
pub(crate) fn generate_raw_models(schema: &Schema, base: &str, views: bool) -> String {
    let mut source = Vec::new();
    let emitter = Emitter::new(schema, base);
    emitter
        .modules(views)
        .render(&emitter, false, &mut source)
        .expect("writing rendered source to memory");
    String::from_utf8(source).expect("rendered source is UTF-8")
}
