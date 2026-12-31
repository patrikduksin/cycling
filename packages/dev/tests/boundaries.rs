use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};

const OWNERS: &[(&str, &str, &[&str])] = &[
    ("device-api", "packages/firmware/device-api", &[]),
    ("terrain", "packages/firmware/terrain", &[]),
    ("wamr", "packages/firmware/wamr", &[]),
    (
        "firmware-services",
        "packages/firmware/services",
        &["device-api"],
    ),
    (
        "firmware-shell",
        "packages/firmware/shell",
        &["device-api", "firmware-services"],
    ),
    (
        "firmware-console",
        "packages/firmware/console",
        &[
            "device-api",
            "firmware-services",
            "firmware-shell",
            "vana",
            "vana-domain",
            "vana-draw",
        ],
    ),
    (
        "vana-domain",
        "packages/firmware/vana-domain",
        &[
            "device-api",
            "firmware-services",
            "firmware-shell",
            "terrain",
        ],
    ),
    (
        "vana-draw",
        "packages/firmware/vana-draw",
        &["device-api", "firmware-shell"],
    ),
    (
        "vana",
        "packages/firmware/vana",
        &[
            "device-api",
            "firmware-services",
            "firmware-shell",
            "terrain",
            "vana-domain",
            "vana-draw",
            "wamr",
        ],
    ),
    (
        "c606-firmware",
        "packages/firmware/c606",
        &[
            "device-api",
            "firmware-services",
            "firmware-shell",
            "firmware-console",
            "vana",
            "vana-domain",
            "vana-draw",
            "terrain",
        ],
    ),
    (
        "shell-simulator",
        "packages/dev/simulator",
        &[
            "device-api",
            "firmware-services",
            "firmware-shell",
            "firmware-console",
            "vana",
            "vana-domain",
            "vana-draw",
            "terrain",
        ],
    ),
];
const HARDWARE: &[&str] = &[
    "esp_hal",
    "esp32s3",
    "esp_radio",
    "esp_rtos",
    "esp_storage",
    "esp_alloc",
    "esp_println",
    "esp_backtrace",
    "esp_bootloader_esp_idf",
    "c606_firmware",
    "shell_simulator",
];
const COMPOSERS: &[&str] = &["c606-firmware", "shell-simulator"];

const DEVICE_COMPOSITION: &[&str] = &[
    "packages/firmware/c606/src/main.rs",
    "packages/firmware/c606/src/app.rs",
    "packages/firmware/c606/src/commands.rs",
    "packages/firmware/c606/src/logging.rs",
    "packages/firmware/c606/src/trace.rs",
    "packages/firmware/c606/src/world.rs",
];
const DEVICE_PARTS: &[&str] = &[
    "firmware_shell",
    "firmware_console",
    "vana",
    "vana_domain",
    "vana_draw",
    "shell_simulator",
    "main",
    "commands",
    "logging",
    "trace",
    "world",
];
const TEST_SOURCE_SEAMS: &[(&str, &[&str])] = &[(
    "packages/firmware/c606/tests/ant_power.rs",
    &[
        "../src/drivers/ant_protocol.rs",
        "../src/capabilities/ant.rs",
    ],
)];
const GENERATED_MODULES: &[(&str, &str)] = &[
    ("packages/firmware/c606/src/lib.rs", "fitted.rs"),
    ("packages/firmware/vana-draw/src/lib.rs", "limits.rs"),
    ("packages/dev/simulator/src/lib.rs", "models.rs"),
];

const STACK_STATE_WAITER: (&str, &str) = ("packages/firmware/c606/src/drivers/wifi.rs", "network");
const STACK_STATE_WAITS: &[&str] = &[
    "wait_config_up",
    "wait_config_down",
    "wait_link_up",
    "wait_link_down",
];

const CORE_OWNERS: &[&str] = &["core 0", "core 1", "either core, because"];
const CORE_RULE: &str = "the device crate's statics are reached from two cores: open the doc comment of a `static mut`, `unsafe impl Send` or `unsafe impl Sync` with `SAFETY:` and the core that owns it (`core 0`, `core 1`, or `either core, because …`)";
const APP: &str = "packages/firmware/c606/src/app.rs";
const APP_INTERRUPTS: &[&str] = &["into_async", "set_interrupt_handler"];
const APP_RULE: &str = "the app core takes no peripheral interrupt: every driver it owns is blocking. Bind interrupts in board.rs, on the radio core";

const CAPABILITY_RULE: &str = "a device-api trait declares how each method is recorded: mark it #[capability(id = N)] (packages/firmware/device-api/src/capability.rs)";
const VANA: &[&str] = &[
    "packages/firmware/vana/",
    "packages/firmware/vana-domain/",
    "packages/firmware/vana-draw/",
];
const CONSOLE_RULE: &str = "device_api::console is the terminal task's byte pipe, outside the recorded world: VANA and the shell reach the console only through commands";
const ALIAS_RULE: &str =
    "write `device_api::` in full in VANA and the shell: an alias hides a reach to the console";

const COMPOSE: &str = "packages/firmware/vana/src/compose/";
const PIXEL_RULE: &str = "a numeric `Rect { … }` edge outside `packages/firmware/vana/src/compose/`: give the box to a tile of the screen's tree and read it back (`Laid::box_of`, `Placed::rect`), or measure from a box the tree or `at.screen()` gives with `at.unit(n)`";

const LINE_LIMIT: usize = 2000;
const GENERATED: &str = "Do not edit by hand.";
const LINE_CEILINGS: &[(&str, usize)] = &[
    ("packages/dev/simulator/src/session.rs", 2776),
    ("packages/firmware/vana/src/screens/ride/map/tests.rs", 2242),
    ("packages/firmware/vana/src/app/tests/recording.rs", 2111),
];

const DOCUMENTS: &[&str] = &[
    "AGENTS.md",
    "CONTRIBUTING.md",
    "README.md",
    "docs",
    ".agents",
];
const TRACKED_ROOTS: &[&str] = &[
    "apps/",
    "packages/",
    "devices/",
    ".githooks/",
    "tools/",
    "docs/",
    ".agents/",
    "web/",
    "nix/",
    "vendor/",
];

type Findings = Vec<(usize, String)>;

fn root() -> PathBuf {
    PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo")).join("../..")
}

fn rust_files(root: &Path, directory: &str) -> Vec<String> {
    fn walk(path: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let mut found = Vec::new();
    for folder in ["src", "tests", "examples", "benches"] {
        walk(&root.join(directory).join(folder), &mut found);
    }
    if root.join(directory).join("build.rs").exists() {
        found.push(root.join(directory).join("build.rs"));
    }
    let mut names: Vec<String> = found
        .iter()
        .map(|path| {
            path.strip_prefix(root)
                .expect("under the root")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn owner_files(root: &Path) -> Vec<String> {
    OWNERS
        .iter()
        .flat_map(|(_, directory, _)| rust_files(root, directory))
        .collect()
}

fn line(span: Span) -> usize {
    span.start().line
}

fn use_leaves(tree: &syn::UseTree, prefix: &mut Vec<syn::Ident>, out: &mut Vec<Leaf>) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.clone());
            use_leaves(&path.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            let mut segments = prefix.clone();
            segments.push(name.ident.clone());
            out.push(Leaf {
                segments,
                alias: None,
                glob: false,
            });
        }
        syn::UseTree::Rename(rename) => {
            let mut segments = prefix.clone();
            segments.push(rename.ident.clone());
            out.push(Leaf {
                segments,
                alias: Some(rename.rename.to_string()),
                glob: false,
            });
        }
        syn::UseTree::Glob(_) => out.push(Leaf {
            segments: prefix.clone(),
            alias: None,
            glob: true,
        }),
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                use_leaves(tree, prefix, out);
            }
        }
    }
}

struct Leaf {
    segments: Vec<syn::Ident>,
    alias: Option<String>,
    glob: bool,
}

fn visit_macro_arguments<V: for<'a> Visit<'a>>(visitor: &mut V, mac: &syn::Macro) {
    let parser = Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated;
    if let Ok(arguments) = syn::parse::Parser::parse2(parser, mac.tokens.clone()) {
        for argument in &arguments {
            visitor.visit_expr(argument);
        }
    }
}

#[test]
fn packages_depend_only_in_the_allowed_directions() {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .current_dir(root())
        .output()
        .expect("cargo runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&out.stdout).expect("metadata JSON");
    let mut failures = Vec::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        let Some((_, _, allowed)) = OWNERS.iter().find(|(owner, _, _)| *owner == name) else {
            continue;
        };
        for dependency in package["dependencies"].as_array().expect("dependencies") {
            let dependency = dependency["name"].as_str().expect("dependency name");
            let owned = OWNERS.iter().any(|(owner, _, _)| *owner == dependency);
            if owned && !allowed.contains(&dependency)
                || !COMPOSERS.contains(&name)
                    && HARDWARE.contains(&dependency.replace('-', "_").as_str())
            {
                failures.push(format!("{name}: prohibited dependency on {dependency}"));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

struct Routing<'p> {
    portable: bool,
    allowed_paths: &'p [&'p str],
    generated: Option<&'p str>,
    findings: Findings,
}

impl<'ast> Visit<'ast> for Routing<'_> {
    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        let at = line(attribute.pound_token.span);
        match &attribute.meta {
            syn::Meta::NameValue(pair) if pair.path.is_ident("path") => {
                let allowed = matches!(&pair.value, syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(target), .. })
                    if self.allowed_paths.contains(&target.value().as_str()));
                if !allowed {
                    self.findings.push((
                        at,
                        "source indirection: use ordinary package modules".into(),
                    ));
                }
            }
            syn::Meta::List(list)
                if list.path.is_ident("cfg") || list.path.is_ident("cfg_attr") =>
            {
                if list.path.is_ident("cfg_attr") && has_path_key(&list.tokens) {
                    self.findings.push((
                        at,
                        "source indirection: use ordinary package modules".into(),
                    ));
                }
                if self.portable && names_a_board(&list.tokens) {
                    self.findings
                        .push((at, "board-specific condition in portable code".into()));
                }
            }
            _ => {}
        }
        visit::visit_attribute(self, attribute);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac.path.is_ident("include") && !self.includes_generated(&mac.tokens) {
            self.findings.push((
                line(mac.bang_token.span),
                "source indirection: use ordinary package modules".into(),
            ));
        }
        if self.portable && mac.path.is_ident("cfg") && names_a_board(&mac.tokens) {
            self.findings.push((
                line(mac.bang_token.span),
                "board-specific condition in portable code".into(),
            ));
        }
        self.macro_tokens(mac.tokens.clone());
        visit::visit_macro(self, mac);
    }
}

impl Routing<'_> {
    fn includes_generated(&self, tokens: &TokenStream) -> bool {
        self.generated.is_some_and(|name| {
            tokens.to_string().replace(' ', "") == format!("concat!(env!(\"OUT_DIR\"),\"/{name}\")")
        })
    }

    /// A macro's body is tokens to syn, so `macro_rules!` and macro arguments
    /// are read as tokens: `include!`, `cfg!` and `#[...]` attributes.
    fn macro_tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        for (index, token) in tokens.iter().enumerate() {
            let next = tokens.get(index + 1);
            let bang = matches!(next, Some(TokenTree::Punct(punct)) if punct.as_char() == '!');
            match token {
                TokenTree::Ident(ident) if ident == "include" && bang => self.findings.push((
                    line(ident.span()),
                    "source indirection: use ordinary package modules".into(),
                )),
                TokenTree::Ident(ident) if ident == "cfg" && bang && self.portable => {
                    if let Some(TokenTree::Group(group)) = tokens.get(index + 2)
                        && names_a_board(&group.stream())
                    {
                        self.findings.push((
                            line(ident.span()),
                            "board-specific condition in portable code".into(),
                        ));
                    }
                }
                TokenTree::Punct(punct) if punct.as_char() == '#' => {
                    let group = match (next, tokens.get(index + 2)) {
                        (Some(TokenTree::Group(group)), _) => Some(group),
                        (Some(TokenTree::Punct(inner)), Some(TokenTree::Group(group)))
                            if inner.as_char() == '!' =>
                        {
                            Some(group)
                        }
                        _ => None,
                    };
                    if let Some(group) =
                        group.filter(|group| group.delimiter() == Delimiter::Bracket)
                        && let Ok(attributes) = syn::parse::Parser::parse2(
                            syn::Attribute::parse_outer,
                            quote_attribute(group),
                        )
                    {
                        for attribute in &attributes {
                            self.visit_attribute(attribute);
                        }
                    }
                }
                TokenTree::Group(group) => self.macro_tokens(group.stream()),
                _ => {}
            }
        }
    }
}

/// `#` and the bracketed group, as an outer attribute syn can parse.
fn quote_attribute(group: &proc_macro2::Group) -> TokenStream {
    let pound = proc_macro2::Punct::new('#', proc_macro2::Spacing::Alone);
    [TokenTree::Punct(pound), TokenTree::Group(group.clone())]
        .into_iter()
        .collect()
}

fn has_path_key(tokens: &TokenStream) -> bool {
    let tokens: Vec<TokenTree> = tokens.clone().into_iter().collect();
    tokens.windows(2).any(|pair| {
        matches!(&pair[0], TokenTree::Ident(ident) if ident == "path")
            && matches!(&pair[1], TokenTree::Punct(punct) if punct.as_char() == '=')
    }) || tokens
        .iter()
        .any(|token| matches!(token, TokenTree::Group(group) if has_path_key(&group.stream())))
}

fn names_a_board(tokens: &TokenStream) -> bool {
    let text = tokens.to_string().to_lowercase();
    ["c606", "esp32", "magene"]
        .iter()
        .any(|board| text.contains(board))
}

fn routing(file: &syn::File, path: &str) -> Findings {
    let owner = OWNERS
        .iter()
        .find(|(_, directory, _)| path.starts_with(&format!("{directory}/")))
        .map(|(owner, _, _)| *owner);
    let mut visitor = Routing {
        portable: owner.is_some_and(|owner| !COMPOSERS.contains(&owner)),
        allowed_paths: TEST_SOURCE_SEAMS
            .iter()
            .find(|(seam, _)| *seam == path)
            .map_or(&[], |(_, allowed)| allowed),
        generated: GENERATED_MODULES
            .iter()
            .find(|(module, _)| *module == path)
            .map(|(_, name)| *name),
        findings: Vec::new(),
    };
    visitor.visit_file(file);
    visitor.findings
}

#[derive(Default)]
struct DeviceParts {
    findings: Findings,
}

impl<'ast> Visit<'ast> for DeviceParts {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        let leading = path.segments.len().saturating_sub(1);
        for segment in path.segments.iter().take(leading) {
            if DEVICE_PARTS.contains(&segment.ident.to_string().as_str()) {
                self.findings.push((
                    line(segment.ident.span()),
                    format!("prohibited dependency on {}", segment.ident),
                ));
            }
        }
        visit::visit_path(self, path);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let mut leaves = Vec::new();
        use_leaves(&item.tree, &mut Vec::new(), &mut leaves);
        for ident in leaves.iter().flat_map(|leaf| &leaf.segments) {
            if DEVICE_PARTS.contains(&ident.to_string().as_str()) {
                self.findings.push((
                    line(ident.span()),
                    format!("prohibited dependency on {ident}"),
                ));
            }
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if DEVICE_PARTS.contains(&item.ident.to_string().as_str()) {
            self.findings.push((
                line(item.ident.span()),
                format!("prohibited dependency on {}", item.ident),
            ));
        }
        visit::visit_item_mod(self, item);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if DEVICE_PARTS.contains(&item.ident.to_string().as_str()) {
            self.findings.push((
                line(item.ident.span()),
                format!("prohibited dependency on {}", item.ident),
            ));
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        visit::visit_macro(self, mac);
        visit_macro_arguments(self, mac);
    }
}

fn device_parts(file: &syn::File, _: &str) -> Findings {
    let mut visitor = DeviceParts::default();
    visitor.visit_file(file);
    visitor.findings
}

#[derive(Default)]
struct StackWaits<'p> {
    path: &'p str,
    functions: Vec<String>,
    findings: Findings,
}

impl StackWaits<'_> {
    fn judge(&mut self, method: &syn::Ident) {
        let name = method.to_string();
        if !STACK_STATE_WAITS.contains(&name.as_str()) {
            return;
        }
        let function = self.functions.last().map(String::as_str);
        if (self.path, function) != (STACK_STATE_WAITER.0, Some(STACK_STATE_WAITER.1)) {
            self.findings.push((line(method.span()), format!(
                "{name} outside `network`: embassy-net wakes one task per stack, and a second one makes both spin; use config_up or config_down in {} (at most CONFIG_WAITERS of them at once)",
                STACK_STATE_WAITER.0
            )));
        }
    }
}

impl<'ast> Visit<'ast> for StackWaits<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.functions.push(item.sig.ident.to_string());
        visit::visit_item_fn(self, item);
        self.functions.pop();
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.functions.push(item.sig.ident.to_string());
        visit::visit_impl_item_fn(self, item);
        self.functions.pop();
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.judge(&call.method);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(function) = &*call.func
            && let Some(last) = function.path.segments.last()
        {
            self.judge(&last.ident);
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        visit::visit_macro(self, mac);
        visit_macro_arguments(self, mac);
    }
}

fn stack_waits(file: &syn::File, path: &str) -> Findings {
    let mut visitor = StackWaits {
        path,
        ..StackWaits::default()
    };
    visitor.visit_file(file);
    visitor.findings
}

#[derive(Default)]
struct CoreOwners {
    findings: Findings,
}

impl CoreOwners {
    fn judge(&mut self, attributes: &[syn::Attribute], span: Span, what: &str) {
        let doc: Vec<String> = attributes
            .iter()
            .filter_map(|attribute| match &attribute.meta {
                syn::Meta::NameValue(pair) if pair.path.is_ident("doc") => match &pair.value {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(text),
                        ..
                    }) => Some(text.value()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        let doc = doc
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let owned = doc.split_once("SAFETY:").is_some_and(|(_, owner)| {
            CORE_OWNERS
                .iter()
                .any(|core| owner.trim_start().starts_with(core))
        });
        if !owned {
            self.findings
                .push((line(span), format!("{what}: {CORE_RULE}")));
        }
    }
}

impl<'ast> Visit<'ast> for CoreOwners {
    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        if let syn::StaticMutability::Mut(_) = item.mutability {
            self.judge(
                &item.attrs,
                item.ident.span(),
                &format!("static mut {}", item.ident),
            );
        }
        visit::visit_item_static(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if let (Some(unsafety), Some((_, path, _))) = (item.unsafety, &item.trait_)
            && let Some(last) = path.segments.last()
            && (last.ident == "Send" || last.ident == "Sync")
        {
            self.judge(
                &item.attrs,
                unsafety.span,
                &format!("unsafe impl {}", last.ident),
            );
        }
        visit::visit_item_impl(self, item);
    }
}

fn core_owners(file: &syn::File, _: &str) -> Findings {
    let mut visitor = CoreOwners::default();
    visitor.visit_file(file);
    visitor.findings
}

#[derive(Default)]
struct AppInterrupts {
    findings: Findings,
}

impl AppInterrupts {
    fn judge(&mut self, name: &syn::Ident) {
        if APP_INTERRUPTS.iter().any(|binds| name == binds) {
            self.findings
                .push((line(name.span()), format!("{name} in {APP}: {APP_RULE}")));
        }
    }
}

impl<'ast> Visit<'ast> for AppInterrupts {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.judge(&call.method);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if let Some(last) = path.path.segments.last() {
            self.judge(&last.ident);
        }
        visit::visit_expr_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        visit::visit_macro(self, mac);
        visit_macro_arguments(self, mac);
    }
}

fn app_interrupts(file: &syn::File, _: &str) -> Findings {
    let mut visitor = AppInterrupts::default();
    visitor.visit_file(file);
    visitor.findings
}

#[derive(Default)]
struct Capabilities {
    findings: Findings,
}

impl<'ast> Visit<'ast> for Capabilities {
    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        let marked = item
            .attrs
            .iter()
            .any(|attribute| matches!(&attribute.meta, syn::Meta::List(list) if list.path.is_ident("capability")));
        if !matches!(item.vis, syn::Visibility::Inherited) && !marked {
            self.findings.push((
                line(item.trait_token.span),
                format!("`{}`: {CAPABILITY_RULE}", item.ident),
            ));
        }
        visit::visit_item_trait(self, item);
    }
}

fn capabilities(file: &syn::File, _: &str) -> Findings {
    let mut visitor = Capabilities::default();
    visitor.visit_file(file);
    visitor.findings
}

#[derive(Default)]
struct ConsoleReach {
    findings: Findings,
}

impl<'ast> Visit<'ast> for ConsoleReach {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let mut leaves = Vec::new();
        use_leaves(&item.tree, &mut Vec::new(), &mut leaves);
        for leaf in leaves {
            let names: Vec<String> = leaf.segments.iter().map(ToString::to_string).collect();
            let Some(start) = names.iter().position(|name| name == "device_api") else {
                continue;
            };
            let at = line(leaf.segments[start].span());
            let rest = &names[start + 1..];
            if leaf.alias.is_some() && (rest.is_empty() || rest == ["self"]) {
                self.findings.push((at, ALIAS_RULE.into()));
            } else if rest.first().is_some_and(|name| name == "console")
                || leaf.glob && rest.is_empty()
            {
                self.findings.push((at, CONSOLE_RULE.into()));
            }
        }
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if item.ident == "device_api" && item.rename.is_some() {
            self.findings
                .push((line(item.ident.span()), ALIAS_RULE.into()));
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let names: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        if names
            .windows(2)
            .any(|pair| pair[0] == "device_api" && pair[1] == "console")
        {
            self.findings
                .push((line(path.segments[0].ident.span()), CONSOLE_RULE.into()));
        }
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        visit::visit_macro(self, mac);
        visit_macro_arguments(self, mac);
    }
}

fn console_reach(file: &syn::File, _: &str) -> Findings {
    let mut visitor = ConsoleReach::default();
    visitor.visit_file(file);
    let unique: BTreeSet<_> = visitor.findings.into_iter().collect();
    unique.into_iter().collect()
}

#[derive(Default)]
struct PixelRects {
    findings: Findings,
}

fn is_test_module(item: &syn::ItemMod) -> bool {
    item.attrs.iter().any(|attribute| {
        matches!(&attribute.meta, syn::Meta::List(list)
            if list.path.is_ident("cfg") && list.tokens.to_string() == "test")
    })
}

impl<'ast> Visit<'ast> for PixelRects {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_test_module(item) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_expr_struct(&mut self, literal: &'ast syn::ExprStruct) {
        let rect = literal
            .path
            .segments
            .last()
            .is_some_and(|last| last.ident == "Rect");
        let numeric = literal.fields.iter().any(|field| {
            matches!(&field.member, syn::Member::Named(name)
                if ["left", "top", "right", "bottom"].iter().any(|edge| name == edge))
                && matches!(
                    &field.expr,
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Int(_),
                        ..
                    })
                )
        });
        if rect && numeric {
            self.findings
                .push((line(literal.brace_token.span.open()), PIXEL_RULE.into()));
        }
        visit::visit_expr_struct(self, literal);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        visit::visit_macro(self, mac);
        visit_macro_arguments(self, mac);
    }
}

fn in_vana(path: &str) -> bool {
    VANA.iter().any(|crate_dir| path.starts_with(crate_dir))
}

fn is_test_file(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts[..parts.len() - 1].contains(&"tests") || parts.last() == Some(&"tests.rs")
}

fn pixel_rects(file: &syn::File, _: &str) -> Findings {
    let mut visitor = PixelRects::default();
    visitor.visit_file(file);
    visitor.findings
}

fn oversized(text: &str, path: &str, ceilings: &[(&str, usize)]) -> Option<String> {
    if text[..text.len().min(400)].contains(GENERATED) {
        return None;
    }
    let lines = text.matches('\n').count();
    let reason = match ceilings.iter().find(|(name, _)| *name == path) {
        None if lines > LINE_LIMIT => {
            format!("over the {LINE_LIMIT}-line limit: split it by what each part owns")
        }
        Some((_, ceiling)) if lines > *ceiling => {
            format!("past its ceiling of {ceiling}: put the addition in a file of its own")
        }
        Some(_) if lines <= LINE_LIMIT => {
            format!("under the {LINE_LIMIT}-line limit: delete its LINE_CEILINGS entry")
        }
        _ => return None,
    };
    Some(format!("{lines} lines, {reason}"))
}

type Check = fn(&syn::File, &str) -> Findings;
type Scope = fn(&str) -> bool;

const RULES: &[(Scope, Check)] = &[
    (|_| true, routing),
    (
        |path| {
            path.starts_with("packages/firmware/c606/")
                && !DEVICE_COMPOSITION.contains(&path)
                && !path.starts_with("packages/firmware/c606/tests/")
        },
        device_parts,
    ),
    (
        |path| path.starts_with("packages/firmware/c606/"),
        stack_waits,
    ),
    (
        |path| path.starts_with("packages/firmware/c606/src/"),
        core_owners,
    ),
    (
        |path| path == APP || path.starts_with("packages/firmware/c606/src/app/"),
        app_interrupts,
    ),
    (
        |path| {
            path.starts_with("packages/firmware/device-api/src/")
                && !path.starts_with("packages/firmware/device-api/src/journal")
        },
        capabilities,
    ),
    (
        |path| in_vana(path) || path.starts_with("packages/firmware/shell/"),
        console_reach,
    ),
    (
        |path| in_vana(path) && !path.starts_with(COMPOSE) && !is_test_file(path),
        pixel_rects,
    ),
];

fn source_failures(root: &Path, path: &str) -> Vec<String> {
    let text = std::fs::read_to_string(root.join(path)).expect("readable source");
    let mut failures: Vec<String> = oversized(&text, path, LINE_CEILINGS)
        .map(|reason| format!("{path}: {reason}"))
        .into_iter()
        .collect();
    let rules: Vec<Check> = RULES
        .iter()
        .filter(|(applies, _)| applies(path))
        .map(|(_, check)| *check)
        .collect();
    let file = syn::parse_file(&text).unwrap_or_else(|error| panic!("{path}: {error}"));
    for check in rules {
        failures.extend(
            check(&file, path)
                .into_iter()
                .map(|(line, reason)| format!("{path}:{line}: {reason}")),
        );
    }
    failures
}

#[test]
fn rust_sources_keep_the_boundary_rules_and_size_limits() {
    let root = root();
    let files = owner_files(&root);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut failures: Vec<String> = std::thread::scope(|scope| {
        let parts: Vec<_> = files
            .chunks(files.len().div_ceil(workers).max(1))
            .map(|chunk| {
                let root = &root;
                scope.spawn(move || {
                    chunk
                        .iter()
                        .flat_map(|path| source_failures(root, path))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        parts
            .into_iter()
            .flat_map(|part| part.join().expect("a scan thread panicked"))
            .collect()
    });
    let scanned: HashSet<&str> = files.iter().map(String::as_str).collect();
    failures.extend(
        LINE_CEILINGS
            .iter()
            .filter(|(name, _)| !scanned.contains(name))
            .map(|(name, _)| {
                format!("{name}: LINE_CEILINGS names a file no rule scans: delete its entry")
            }),
    );
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

fn references(text: &str, path: &str) -> Vec<(usize, String, &'static str)> {
    let directory = Path::new(path).parent().unwrap_or(Path::new(""));
    let mut found = Vec::new();
    let mut fenced = false;
    for (number, line) in text.lines().enumerate() {
        fenced ^= line.trim_start().starts_with("```");
        if fenced {
            continue;
        }
        let mut rest = line;
        while let Some(start) = rest.find("](") {
            rest = &rest[start + 2..];
            let Some(end) = rest.find(')') else { break };
            let target = rest[..end].split('#').next().unwrap_or("");
            if !target.is_empty()
                && !target.contains(char::is_whitespace)
                && !target.contains("://")
                && !target.starts_with("mailto:")
            {
                found.push((number + 1, normalize(&directory.join(target)), "links to"));
            }
        }
        for code in line.split('`').skip(1).step_by(2) {
            let code = code
                .rsplit_once(':')
                .filter(|(_, lines)| {
                    !lines.is_empty()
                        && lines
                            .chars()
                            .all(|c| c.is_ascii_digit() || c == ',' || c == '-')
                })
                .map_or(code, |(path, _)| path);
            let pathlike = code.contains('/')
                && code
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_.-/".contains(c));
            if pathlike && TRACKED_ROOTS.iter().any(|root| code.starts_with(root)) {
                found.push((number + 1, code.to_owned(), "names"));
            }
        }
    }
    found
}

fn normalize(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            _ => {}
        }
    }
    let joined = parts.join("/");
    if path.to_string_lossy().ends_with('/') {
        format!("{joined}/")
    } else {
        joined
    }
}

fn git(root: &Path, args: &[&str], input: Option<&str>) -> String {
    use std::io::Write;
    let mut child = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("git runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.unwrap_or("").as_bytes())
        .expect("git reads");
    let out = child.wait_with_output().expect("git finishes");
    String::from_utf8(out.stdout).expect("utf-8 paths")
}

#[test]
fn documents_name_only_paths_that_exist() {
    let root = root();
    let mut tracked: HashSet<String> = HashSet::new();
    for file in git(&root, &["ls-files"], None).lines() {
        let mut path = Path::new(file);
        tracked.insert(file.to_owned());
        while let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            tracked.insert(parent.to_string_lossy().into_owned());
            path = parent;
        }
    }
    let documents: Vec<String> = git(&root, &["ls-files", "--", "*.md"], None)
        .lines()
        .filter(|path| {
            DOCUMENTS
                .iter()
                .any(|document| *path == *document || path.starts_with(&format!("{document}/")))
        })
        .map(str::to_owned)
        .collect();
    let mut missing = Vec::new();
    for document in &documents {
        let text = std::fs::read_to_string(root.join(document)).expect("readable document");
        for (number, target, verb) in references(&text, document) {
            if !tracked.contains(target.trim_end_matches('/')) {
                missing.push((document.clone(), number, target, verb));
            }
        }
    }
    let candidates: String = missing
        .iter()
        .map(|(_, _, target, _)| format!("{target}\n"))
        .collect();
    let ignored: HashSet<String> = git(&root, &["check-ignore", "--stdin"], Some(&candidates))
        .lines()
        .map(str::to_owned)
        .collect();
    let failures: Vec<String> = missing
        .iter()
        .filter(|(_, _, target, _)| !ignored.contains(target))
        .map(|(document, number, target, verb)| {
            format!("{document}:{number}: {verb} {target}, which does not exist")
        })
        .collect();
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

fn parsed(source: &str) -> syn::File {
    syn::parse_file(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn lines(findings: Findings) -> Vec<usize> {
    findings.into_iter().map(|(line, _)| line).collect()
}

#[test]
fn routing_refuses_indirection_and_portable_board_names() {
    let portable = "packages/firmware/shell/src/lib.rs";
    for source in [
        "#[path = \"../app.rs\"] mod innocent;",
        "#[cfg_attr(feature = \"unused\", path = \"../app.rs\")] mod innocent;",
        "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));",
        "#[cfg(feature = \"c606\")] fn hidden() {}",
        "fn f() -> bool { cfg!(all(feature = \"other\", feature = \"esp32s3\")) }",
        "#[cfg_attr(any(feature = \"x\", feature = \"magene\"), inline)] fn f() {}",
    ] {
        assert!(!routing(&parsed(source), portable).is_empty(), "{source}");
    }
    let generated = "include!(concat!(env!(\"OUT_DIR\"), \"/limits.rs\"));";
    assert!(routing(&parsed(generated), "packages/firmware/vana-draw/src/lib.rs").is_empty());
    let other = "include!(concat!(env!(\"OUT_DIR\"), \"/other.rs\"));";
    assert!(!routing(&parsed(other), "packages/firmware/vana-draw/src/lib.rs").is_empty());
    let seam = "packages/firmware/c606/tests/ant_power.rs";
    assert!(
        routing(
            &parsed("#[path = \"../src/capabilities/ant.rs\"] mod ant;"),
            seam
        )
        .is_empty()
    );
    assert!(!routing(&parsed("#[path = \"../src/other.rs\"] mod ant;"), seam).is_empty());
    assert!(
        routing(
            &parsed("#[cfg(feature = \"esp32s3\")] fn f() {}"),
            "packages/firmware/c606/src/main.rs"
        )
        .is_empty()
    );
    assert!(
        routing(
            &parsed("// #[path = \"x.rs\"]\nconst S: &str = \"include!(x)\";"),
            portable
        )
        .is_empty()
    );
    for source in [
        "macro_rules! m { () => { include!(\"x.rs\"); } }",
        "macro_rules! m { () => { #[path = \"x.rs\"] mod x; } }",
        "fn f() { debug_assert!(cfg!(feature = \"c606\")); }",
        "macro_rules! m { () => { #[cfg(feature = \"esp32s3\")] fn f() {} } }",
        "#[cfg_attr(a, cfg_attr(b, path = \"x.rs\"))] mod x;",
    ] {
        assert!(!routing(&parsed(source), portable).is_empty(), "{source}");
    }
}

#[test]
fn device_drivers_name_no_composition_module() {
    for source in [
        "use vana::Screen;",
        "use crate::{commands as dispatch};",
        "fn f() { crate::world::bind(); }",
        "mod trace;",
    ] {
        assert!(!device_parts(&parsed(source), "").is_empty(), "{source}");
    }
    for source in [
        "use crate::drivers::display;",
        "fn f() { log::trace!(\"x\"); }",
    ] {
        assert!(device_parts(&parsed(source), "").is_empty(), "{source}");
    }
}

#[test]
fn stack_waits_belong_to_the_network_task() {
    let wifi = STACK_STATE_WAITER.0;
    let publisher = "async fn network(stack: Stack) {\n    loop {\n        stack.wait_config_up().await;\n        stack\n            .wait_config_down()\n            .await;\n    }\n}\n";
    assert!(stack_waits(&parsed(publisher), wifi).is_empty());
    assert_eq!(
        lines(stack_waits(
            &parsed(publisher),
            "packages/firmware/c606/src/drivers/http.rs"
        )),
        [3, 5]
    );
    for helper in [
        "async fn up(stack: Stack) { stack.wait_config_up().await }",
        "async fn verify() { Stack::wait_config_down(&stack).await; }",
        "async fn time_sync() { select(stack.wait_link_down(), timer).await; }",
    ] {
        assert!(
            !stack_waits(&parsed(&format!("{publisher}{helper}")), wifi).is_empty(),
            "{helper}"
        );
    }
}

#[test]
fn shared_statics_name_the_core_that_owns_them() {
    let flagged = "static mut A: u32 = 0;\n/// SAFETY: the pass owns it.\nstatic mut B: u32 = 0;\nstruct C;\n// SAFETY: core 0 only.\nunsafe impl Send for C {}\nunsafe impl core::marker::Sync for C {}\nfn f() {\n    static mut D: u8 = 0;\n}\n";
    assert_eq!(lines(core_owners(&parsed(flagged), "")), [1, 3, 6, 7, 9]);
    for owned in [
        "/// Kept across resets.\n/// SAFETY: core 0: boot and the pass reach it.\nstatic mut A: u32 = 0;",
        "/// SAFETY: core 1, the pass's.\nunsafe impl Send for C {}",
        "/// SAFETY: either core,\n/// because a lock guards it.\nunsafe impl Sync for C {}",
        "static A: u32 = 0;\nunsafe impl Trusted for C {}\nimpl Send for C {}",
    ] {
        assert!(core_owners(&parsed(owned), "").is_empty(), "{owned}");
    }
}

#[test]
fn the_app_core_binds_no_interrupt() {
    let app = "fn run(uart: Uart) {\n    let uart = uart.into_async();\n    Uart::set_interrupt_handler(&mut uart, on_byte);\n    log::info!(\"{}\", f.into_async());\n    uart.write(b\"into_async\");\n}\n";
    assert_eq!(lines(app_interrupts(&parsed(app), APP)), [2, 3, 4]);
}

#[test]
fn device_api_traits_are_marked() {
    assert_eq!(
        lines(capabilities(
            &parsed("pub trait Lamp {\n    fn level(&self) -> u8;\n}"),
            ""
        )),
        [1]
    );
    assert_eq!(
        lines(capabilities(
            &parsed("#[capability(id = 1)]\npub trait A {}\n\npub trait B {}"),
            ""
        )),
        [4]
    );
    for source in [
        "/// Doc.\n#[capability(id = 1)]\n#[allow(unused)]\npub trait Lamp {}",
        "#[capability(\n    id = 5,\n    outside = \"a pipe [not] recorded\",\n)]\npub trait Console {}",
        "trait Private {}",
    ] {
        assert!(capabilities(&parsed(source), "").is_empty(), "{source}");
    }
    for source in [
        "pub(crate) trait Lamp {}",
        "pub unsafe trait Lamp {}",
        "#[capabilities(id = 1)]\npub trait Lamp {}",
    ] {
        assert!(!capabilities(&parsed(source), "").is_empty(), "{source}");
    }
}

#[test]
fn the_console_is_named_only_in_full_and_never_reached() {
    for source in [
        "use device_api::console::Console;",
        "use device_api::{display, console};",
        "use ::device_api::{console::{self}};",
        "use device_api::*;",
        "fn f(c: &mut impl device_api::console::Console) {}",
        "use bridge::device_api::{console::Console};",
    ] {
        let findings = console_reach(&parsed(source), "");
        assert!(
            findings.iter().all(|(_, reason)| reason == CONSOLE_RULE) && !findings.is_empty(),
            "{source}"
        );
    }
    for source in [
        "use device_api as d;",
        "use device_api::{self as d};",
        "extern crate device_api as d;",
        "use bridge::{device_api as d};",
    ] {
        let findings = console_reach(&parsed(source), "");
        assert!(
            findings.iter().all(|(_, reason)| reason == ALIAS_RULE) && !findings.is_empty(),
            "{source}"
        );
    }
    for source in [
        "use device_api::display;",
        "const S: &str = \"device_api::console\";",
        "use device_api::display::*;",
        "mod console { use device_api::sound; }",
        "use device_api::display as d;",
    ] {
        assert!(console_reach(&parsed(source), "").is_empty(), "{source}");
    }
}

#[test]
fn numeric_rect_edges_are_hand_placed_pixels() {
    for source in [
        "fn regions(at: &Scaled) { let r = Rect { left: 0, ..x }; }",
        "fn paint() { let r = Rect { left: 0, top, right: 240, bottom }; }",
        "fn screen() -> Rect {\n    Rect { left: 0, ..x }\n}",
        "fn f() { let v = vec![Rect { top: 4, ..y }]; }",
    ] {
        assert!(!pixel_rects(&parsed(source), "").is_empty(), "{source}");
    }
    for source in [
        "fn paint(placed: &Placed) { let r = Rect { top: placed.top + at.unit(4), ..placed.rect() }; }",
        "#[cfg(test)]\nmod tests {\n    const R: Rect = Rect { left: 1, top: 2, right: 3, bottom: 4 };\n}",
        "pub struct Rect {\n    pub left: usize,\n}\n// Rect { left: 3 }",
    ] {
        assert!(pixel_rects(&parsed(source), "").is_empty(), "{source}");
    }
    assert!(
        is_test_file("packages/firmware/vana/src/ride/tests.rs")
            && is_test_file("packages/firmware/vana/tests/ride.rs")
    );
}

#[test]
fn size_limits_and_ceilings() {
    let long = "fn f() {}\n".repeat(LINE_LIMIT + 1);
    assert!(oversized(&long, "a.rs", &[]).is_some());
    assert!(oversized(&long, "a.rs", &[("a.rs", LINE_LIMIT + 1)]).is_none());
    assert!(oversized(&format!("{long}\n"), "a.rs", &[("a.rs", LINE_LIMIT + 1)]).is_some());
    assert!(oversized(&format!("//! {GENERATED}\n{long}"), "a.rs", &[]).is_none());
    assert!(
        oversized("fn f() {}\n", "a.rs", &[("a.rs", LINE_LIMIT + 1)]).is_some(),
        "a stale ceiling"
    );
}

#[test]
fn document_references_are_links_and_tracked_paths() {
    let document = "[ui](ui.md) [gone](gone.md#top) [site](https://example.com) `packages/firmware/vana/src/lib.rs:12` `packages/firmware/vana/src/gone.rs` `ride/recorder.rs`\n```\n[example](example.md)\n```";
    let found: Vec<(usize, String)> = references(document, "docs/architecture.md")
        .into_iter()
        .map(|(number, target, _)| (number, target))
        .collect();
    assert_eq!(
        found,
        [
            (1, "docs/ui.md".to_owned()),
            (1, "docs/gone.md".to_owned()),
            (1, "packages/firmware/vana/src/lib.rs".to_owned()),
            (1, "packages/firmware/vana/src/gone.rs".to_owned()),
        ]
    );
    assert_eq!(normalize(Path::new("docs/../.local/x/")), ".local/x/");
}
