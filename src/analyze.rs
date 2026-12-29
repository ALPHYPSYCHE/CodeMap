use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::{collections::{BTreeMap, BTreeSet, HashMap}, fmt::Write, path::Path};
use tree_sitter::{Language, Node, Parser};

struct Func { file: usize, owner: String, name: String, sig: String, body: String, calls: Vec<(String, String)> }
#[derive(Default)]
struct File { path: String, family: u8, imports: Vec<String>, types: Vec<(String, Vec<String>)>, notes: Vec<String> }

fn language(ext: &str) -> Option<(Language, u8)> {
    Some(match ext {
        "c" => (tree_sitter_c::LANGUAGE.into(), 1),
        "cpp" | "cc" | "cxx" | "h" | "hpp" | "hh" | "hxx" => (tree_sitter_cpp::LANGUAGE.into(), 1),
        "py" => (tree_sitter_python::LANGUAGE.into(), 2),
        "rs" => (tree_sitter_rust::LANGUAGE.into(), 3),
        "js" | "jsx" | "mjs" | "cjs" => (tree_sitter_javascript::LANGUAGE.into(), 4),
        "ts" => (tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), 4),
        "tsx" => (tree_sitter_typescript::LANGUAGE_TSX.into(), 4),
        "cs" => (tree_sitter_c_sharp::LANGUAGE.into(), 5),
        "java" => (tree_sitter_java::LANGUAGE.into(), 6),
        "go" => (tree_sitter_go::LANGUAGE.into(), 7),
        "sh" | "bash" => (tree_sitter_bash::LANGUAGE.into(), 8),
        _ => return None,
    })
}

fn text<'a>(n: Node, s: &'a str) -> &'a str { n.utf8_text(s.as_bytes()).unwrap_or("") }

/// Hide lines that look like hard-coded secrets (best effort only).
fn redact(t: &str) -> String {
    t.lines().map(|l| {
        let low = l.to_lowercase();
        let key = ["password", "passwd", "secret", "token", "api_key", "apikey", "private_key", "connectionstring"]
            .iter().any(|k| low.contains(k));
        if key && (l.contains('"') || l.contains('\'') || l.contains('`')) { "[REDACTED LINE]" } else { l }
    }).collect::<Vec<_>>().join("\n")
}

fn one_line(t: &str) -> String {
    let s = redact(t).split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 200 { s.chars().take(200).collect::<String>() + "..." } else { s }
}

/// Declaration without its body: holds parameters, return type and base classes.
fn header(n: Node, s: &str) -> String {
    let end = n.child_by_field_name("body").map_or(n.end_byte(), |b| b.start_byte());
    one_line(&s[n.start_byte()..end])
}

fn func_name(n: Node, s: &str) -> Option<String> {
    if let Some(x) = n.child_by_field_name("name") { return Some(text(x, s).into()); }
    // C / C++: find the function_declarator inside the declarator chain
    if let Some(d) = n.child_by_field_name("declarator") {
        let mut stack = vec![d];
        while let Some(x) = stack.pop() {
            if x.kind() == "function_declarator" {
                return x.child_by_field_name("declarator").map(|y| text(y, s).into());
            }
            let mut c = x.walk();
            stack.extend(x.named_children(&mut c));
        }
    }
    // JS / TS: const f = () => {}
    let p = n.parent()?;
    p.child_by_field_name("name").or_else(|| p.child_by_field_name("key")).map(|x| text(x, s).into())
}

fn walk(n: Node, s: &str, id: usize, owner: &str, cur: Option<usize>, depth: u32,
        files: &mut [File], funcs: &mut Vec<Func>) {
    if depth > 400 { return; }
    let (mut owner, mut cur) = (owner.to_string(), cur);
    let kind = n.kind();
    let has_body = n.child_by_field_name("body").is_some();
    match kind {
        "class_specifier" | "struct_specifier" | "enum_specifier" | "class_definition" | "class_declaration"
        | "struct_declaration" | "struct_item" | "enum_item" | "trait_item" | "interface_declaration"
        | "record_declaration" | "enum_declaration" | "impl_item" if has_body => {
            let name = n.child_by_field_name("name").or_else(|| n.child_by_field_name("type"))
                .map_or("<anonymous>", |x| text(x, s));
            owner = name.to_string();
            files[id].types.push((header(n, s), vec![]));
        }
        "function_definition" | "function_item" | "function_declaration" | "method_definition"
        | "method_declaration" | "constructor_declaration" | "local_function_statement"
        | "generator_function_declaration" | "arrow_function" | "function_expression" => {
            // anonymous callbacks stay part of the enclosing function
            let named = !matches!(kind, "arrow_function" | "function_expression")
                || n.parent().map_or(false, |p| matches!(p.kind(), "variable_declarator" | "pair" | "public_field_definition" | "field_definition"));
            // Go methods: the owner is the receiver type
            if let Some(r) = n.child_by_field_name("receiver") {
                owner = text(r, s).trim_matches(|c| c == '(' || c == ')').split_whitespace()
                    .last().unwrap_or("").trim_start_matches('*').to_string();
            }
            if let Some(name) = func_name(n, s).filter(|_| named) {
                let (o, name) = match name.rsplit_once("::") {
                    Some((o, m)) => (o.to_string(), m.to_string()),
                    None => (owner.clone(), name),
                };
                funcs.push(Func { file: id, owner: o, name, sig: header(n, s), body: redact(text(n, s)), calls: vec![] });
                cur = Some(funcs.len() - 1);
            }
        }
        "type_spec" => files[id].types.push((header(n, s), vec![])),
        "method_invocation" | "command" => {
            if let (Some(name), Some(f)) = (n.child_by_field_name("name"), cur) {
                let target = match n.child_by_field_name("object") {
                    Some(obj) => format!("{}.{}", text(obj, s), text(name, s)),
                    None => text(name, s).to_string(),
                };
                let args = n.child_by_field_name("arguments").map_or_else(
                    || s[name.end_byte()..n.end_byte()].to_string(), |a| text(a, s).to_string());
                funcs[f].calls.push((one_line(&target), format!(" {}", one_line(&args))));
            }
        }
        "call_expression" | "call" | "invocation_expression" | "new_expression" | "object_creation_expression" => {
            let target = ["function", "constructor", "type"].iter().find_map(|f| n.child_by_field_name(f));
            if let (Some(t), Some(f)) = (target, cur) {
                let args = n.child_by_field_name("arguments").map_or("()", |a| text(a, s));
                funcs[f].calls.push((one_line(text(t, s)), one_line(args)));
            }
        }
        "preproc_include" | "import_statement" | "import_from_statement" | "use_declaration"
        | "using_directive" | "import_declaration" | "mod_item" if !has_body => files[id].imports.push(one_line(text(n, s))),
        "field_declaration" | "property_declaration" | "public_field_definition" | "field_definition"
        | "enum_variant" | "enumerator" if cur.is_none() => {
            if let Some(t) = files[id].types.last_mut() { t.1.push(one_line(text(n, s))); }
        }
        _ => {}
    }
    let mut c = n.walk();
    for child in n.named_children(&mut c) {
        walk(child, s, id, &owner, cur, depth + 1, files, funcs);
    }
}

fn last_name(t: &str) -> &str {
    let t = t.split('<').next().unwrap_or(t);
    t.rsplit(|c| c == '.' || c == ':' || c == '>').next().unwrap_or(t).trim_matches(|c| c == '?' || c == '!')
}

fn label(f: &Func, files: &[File]) -> String {
    let o = if f.owner.is_empty() { String::new() } else { format!("{}.", f.owner) };
    format!("{}::{o}{}", files[f.file].path, f.name)
}

pub fn run(root: &Path, source: bool, out_file: &Path, progress: &AtomicU32) -> String {
    let (mut files, mut funcs, mut tree, mut skipped) = (Vec::<File>::new(), Vec::new(), Vec::new(), Vec::new());
    let walker = ignore::WalkBuilder::new(root).require_git(false).sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|e| e.depth() == 0 || !["node_modules", "target", "build", "dist", "bin", "obj", "venv", "__pycache__", "vendor"]
            .contains(&e.file_name().to_string_lossy().as_ref()))
        .build();
    let entries: Vec<_> = walker.flatten().collect(); // count first, for the percentage
    for (n, entry) in entries.iter().enumerate() {
        progress.store((n * 90 / entries.len()) as u32, Relaxed);
        let p = entry.path();
        if !entry.file_type().map_or(false, |t| t.is_file()) || p == out_file { continue; }
        let rel = p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
        tree.push(rel.clone()); // hidden files such as .env are never visited
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        let Some((lang, family)) = language(&ext) else { continue };
        if entry.metadata().map_or(true, |m| m.len() > 1_000_000) { skipped.push(rel); continue; }
        let Ok(bytes) = std::fs::read(p) else { skipped.push(rel); continue };
        let src = String::from_utf8_lossy(&bytes);
        let mut parser = Parser::new();
        if parser.set_language(&lang).is_err() { skipped.push(rel); continue; }
        let Some(parsed) = parser.parse(src.as_ref(), None) else { skipped.push(rel); continue };
        let mut file = File { path: rel, family, ..Default::default() };
        if parsed.root_node().has_error() { file.notes.push("WARNING: parse errors, results may be incomplete".into()); }
        for line in src.lines().map(str::trim) {
            let route = ["@app.", "@router.", "[Http", "[Route", "#[get(", "#[post(", "#[put(", "#[delete(", ".route(",
                "app.get(", "app.post(", "app.put(", "app.delete(", "router.get(", "router.post("];
            if route.iter().any(|k| line.contains(k)) { file.notes.push(format!("ROUTE? {}", one_line(line))); }
            if line.starts_with("if __name__") { file.notes.push("ENTRY POINT: __main__ block".into()); }
        }
        files.push(file);
        let id = files.len() - 1;
        walk(parsed.root_node(), &src, id, "", None, 0, &mut files, &mut funcs);
    }

    // Resolve calls by name
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, f) in funcs.iter().enumerate() { by_name.entry(f.name.as_str()).or_default().push(i); }
    let mut calls: Vec<Vec<String>> = vec![vec![]; funcs.len()];
    let mut callers: Vec<BTreeSet<String>> = vec![BTreeSet::new(); funcs.len()];
    let mut deps: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (i, f) in funcs.iter().enumerate() {
        progress.store(90 + (i * 9 / funcs.len()) as u32, Relaxed);
        for (target, args) in &f.calls {
            let name = last_name(target);
            let mut c: Vec<usize> = by_name.get(name).into_iter().flatten().copied()
                .filter(|&j| files[funcs[j].file].family == files[f.file].family).collect();
            let local = target == name || target.starts_with("self.") || target.starts_with("this.") || target.starts_with("this->");
            // narrow candidates: same class first, then same file
            if local {
                for same_class in [true, false] {
                    let n: Vec<usize> = c.iter().copied().filter(|&j| funcs[j].file == f.file || same_class)
                        .filter(|&j| !same_class || funcs[j].owner == f.owner).collect();
                    if !n.is_empty() { c = n; break; }
                }
            }
            let result = match c.as_slice() {
                [] => "(external/unknown)".to_string(),
                [j] => {
                    callers[*j].insert(label(f, &files));
                    if funcs[*j].file != f.file { deps.entry(f.file).or_default().insert(funcs[*j].file); }
                    format!("{} {}", if local { "=>" } else { "~> (probable)" }, label(&funcs[*j], &files))
                }
                many => format!("?? ambiguous: {}", many.iter().take(4).map(|&j| label(&funcs[j], &files)).collect::<Vec<_>>().join(" | ")),
            };
            calls[i].push(format!("{target}{args}  {result}"));
        }
    }

    let mut o = String::new();
    let _ = writeln!(o, "PROJECT: {}\nFiles: {}  Parsed: {}  Functions: {}", root.file_name().unwrap_or_default().to_string_lossy(), tree.len(), files.len(), funcs.len());
    o += "Legend: => name match in local scope, ~> probable, ?? ambiguous. All links are static, name-based estimates.\n\n=== STRUCTURE ===\n";
    for t in &tree { let _ = writeln!(o, "{t}"); }
    o += "\n=== FILE DEPENDENCIES (from calls) ===\n";
    for (a, bs) in &deps {
        let _ = writeln!(o, "{} -> {}", files[*a].path, bs.iter().map(|&b| files[b].path.as_str()).collect::<Vec<_>>().join(", "));
    }
    o += "\n=== ENTRY POINTS ===\n";
    for f in funcs.iter().filter(|f| f.name == "main" || f.name == "Main") { let _ = writeln!(o, "{}", label(f, &files)); }
    o += "\n=== DETAILS ===\n";
    for (id, file) in files.iter().enumerate() {
        let _ = writeln!(o, "\n--- FILE: {} ---", file.path);
        for x in file.notes.iter().chain(&file.imports) { let _ = writeln!(o, "  {x}"); }
        for (head, fields) in &file.types {
            let _ = writeln!(o, "  TYPE: {head}");
            for x in fields { let _ = writeln!(o, "    MEMBER: {x}"); }
        }
        for (i, f) in funcs.iter().enumerate().filter(|(_, f)| f.file == id) {
            let _ = writeln!(o, "  FUNCTION: {}\n    SIGNATURE: {}", label(f, &files), f.sig);
            for c in &calls[i] { let _ = writeln!(o, "    CALLS: {c}"); }
            for c in &callers[i] { let _ = writeln!(o, "    CALLED BY: {c}"); }
            if source { let _ = writeln!(o, "    SOURCE:\n{}", f.body); }
        }
    }
    if !skipped.is_empty() { let _ = writeln!(o, "\n=== SKIPPED (too large or unreadable) ===\n{}", skipped.join("\n")); }
    o
}
