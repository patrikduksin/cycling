use super::expand;
use syn::ItemTrait;

fn expanded(source: &str) -> syn::Result<String> {
    let mut item: ItemTrait = syn::parse_str(source).expect("the case parses as a trait");
    let at = item
        .attrs
        .iter()
        .position(|attr| attr.path().is_ident("capability"))
        .expect("the case carries #[capability(..)]");
    let attr = item.attrs.remove(at);
    let args = attr.meta.require_list()?.tokens.clone();
    expand(args, item).map(|tokens| tokens.to_string())
}

/// Each case is a declaration the attribute refuses and the nearest one it
/// accepts.
#[test]
fn the_attribute_refuses_each_malformed_declaration_and_accepts_its_fix() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "A method can't have a body: it would exist unrecorded.",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(&self) -> u8 { 0 } }",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(&self) -> u8; }",
        ),
        (
            "A method needs a kind.",
            "#[capability(id = 200)] trait Lamp { fn level(&self) -> u8; }",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(&self) -> u8; }",
        ),
        (
            "An unknown kind is refused.",
            "#[capability(id = 200)] trait Lamp { #[watch] fn level(&self) -> u8; }",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(&self) -> u8; }",
        ),
        (
            "An unknown argument role is refused.",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&mut self, level: u8, #[time] now: u64) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&mut self, level: u8, #[clock] now: u64) -> bool; }",
        ),
        (
            "An observe only reads, so it takes `&self`.",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(&mut self) -> u8; }",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(&self) -> u8; }",
        ),
        (
            "A request acts on the device, so it takes `&mut self`.",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&self, level: u8) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&mut self, level: u8) -> bool; }",
        ),
        (
            "A typed receiver is refused: the receiver is `&self` or `&mut self`.",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(self: &Self) -> u8; }",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(&self) -> u8; }",
        ),
        (
            "`#[out]` marks a `&mut` buffer.",
            "#[capability(id = 200)] trait Lamp { #[take] fn read(&mut self, #[out] out: &[u8]) -> usize; }",
            "#[capability(id = 200)] trait Lamp { #[take] fn read(&mut self, #[out] out: &mut [u8]) -> usize; }",
        ),
        (
            "`#[input]` marks a `&` buffer.",
            "#[capability(id = 200)] trait Lamp { #[sink] fn write(&mut self, #[input] bytes: &mut [u8]) -> usize; }",
            "#[capability(id = 200)] trait Lamp { #[sink] fn write(&mut self, #[input] bytes: &[u8]) -> usize; }",
        ),
        (
            "`#[out]` belongs to a take or a media read.",
            "#[capability(id = 200)] trait Lamp { #[sink] fn read(&mut self, #[out] out: &mut [u8]) -> usize; }",
            "#[capability(id = 200)] trait Lamp { #[take] fn read(&mut self, #[out] out: &mut [u8]) -> usize; }",
        ),
        (
            "`#[input]` belongs to a sink or a media write.",
            "#[capability(id = 200)] trait Lamp { #[take] fn write(&mut self, #[input] bytes: &[u8]) -> usize; }",
            "#[capability(id = 200)] trait Lamp { #[sink] fn write(&mut self, #[input] bytes: &[u8]) -> usize; }",
        ),
        (
            "`#[at]` belongs to a media method.",
            "#[capability(id = 200)] trait Lamp { #[request] fn seek(&mut self, #[at] sector: u64) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[request] fn seek(&mut self, sector: u64) -> bool; }",
        ),
        (
            "`#[len]` belongs to a media erase.",
            "#[capability(id = 200)] trait Lamp { #[media(write)] fn put(&mut self, #[at] at: u64, #[input] bytes: &[u8], #[len] len: usize) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[media(write)] fn put(&mut self, #[at] at: u64, #[input] bytes: &[u8]) -> bool; }",
        ),
        (
            "A media method marks its address with `#[at]`.",
            "#[capability(id = 200)] trait Lamp { #[media(erase)] fn erase(&mut self, at: u64, #[len] len: usize) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[media(erase)] fn erase(&mut self, #[at] at: u64, #[len] len: usize) -> bool; }",
        ),
        (
            "A media read takes exactly one `#[out]` buffer.",
            "#[capability(id = 200)] trait Lamp { #[media(read)] fn read(&mut self, #[at] at: u64) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[media(read)] fn read(&mut self, #[at] at: u64, #[out] out: &mut [u8]) -> bool; }",
        ),
        (
            "A borrowed argument without a role is refused: it is a buffer.",
            "#[capability(id = 200)] trait Lamp { #[sink] fn write(&mut self, bytes: &[u8]) -> usize; }",
            "#[capability(id = 200)] trait Lamp { #[sink] fn write(&mut self, #[input] bytes: &[u8]) -> usize; }",
        ),
        (
            "Only a sink or an unrecorded method takes a callback.",
            "#[capability(id = 200)] trait Lamp { #[request] fn draw(&mut self, row: impl FnMut(usize)) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[sink] fn draw(&mut self, row: impl FnMut(usize)) -> bool; }",
        ),
        (
            "A callback takes no role.",
            "#[capability(id = 200)] trait Lamp { #[sink] fn draw(&mut self, #[input] row: impl FnMut(usize)) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[sink] fn draw(&mut self, row: impl FnMut(usize)) -> bool; }",
        ),
        (
            "A method takes one callback.",
            "#[capability(id = 200)] trait Lamp { #[sink] fn draw(&mut self, row: impl FnMut(usize), done: impl FnMut()) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[sink] fn draw(&mut self, row: impl FnMut(usize), done: bool) -> bool; }",
        ),
        (
            "An argument has one role.",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&mut self, #[clock] #[clock] now: u64) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&mut self, #[clock] now: u64) -> bool; }",
        ),
        (
            "An unkeyed observe takes no key argument.",
            "#[capability(id = 200)] trait Lamp { #[observe] fn level(&self, channel: u8) -> u8; }",
            "#[capability(id = 200)] trait Lamp { #[observe(keyed)] fn level(&self, channel: u8) -> u8; }",
        ),
        (
            "`refreshes` belongs to a take, a request or a sink.",
            "#[capability(id = 200)] trait Lamp { #[command(refreshes)] fn next(&mut self) -> Option<u8>; }",
            "#[capability(id = 200)] trait Lamp { #[take(refreshes)] fn next(&mut self) -> Option<u8>; }",
        ),
        (
            "Empty parentheses are refused.",
            "#[capability(id = 200)] trait Lamp { #[request()] fn set(&mut self, level: u8) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&mut self, level: u8) -> bool; }",
        ),
        (
            "An option is given once.",
            "#[capability(id = 200)] trait Lamp { #[request(refreshes, refreshes)] fn set(&mut self, level: u8) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[request(refreshes, redact)] fn set(&mut self, level: u8) -> bool; }",
        ),
        (
            "A request that `repeats` is recorded when it differs from its last record or changes an observation, so it `refreshes`.",
            "#[capability(id = 200)] trait Lamp { #[request(repeats)] fn keep(&mut self, level: u8) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[request(refreshes, repeats)] fn keep(&mut self, level: u8) -> bool; }",
        ),
        (
            "A method exists in every build: `#[cfg]` would leave the table listing a method the trait lacks.",
            "#[capability(id = 200)] trait Lamp { #[cfg(test)] #[observe] fn level(&self) -> u8; }",
            "#[capability(id = 200)] trait Lamp { #[allow(unused)] #[observe] fn level(&self) -> u8; }",
        ),
        (
            "So does an argument.",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&mut self, #[cfg(test)] level: u8) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[request] fn set(&mut self, #[allow(unused)] level: u8) -> bool; }",
        ),
        (
            "A method returns a named type: an `impl Trait` can't be recorded.",
            "#[capability(id = 200)] trait Lamp { #[derived] fn next(&self) -> impl Iterator<Item = u8>; }",
            "#[capability(id = 200)] trait Lamp { #[derived] fn next(&self) -> Option<u8>; }",
        ),
        (
            "A derived method is never recorded, so it has nothing to redact.",
            "#[capability(id = 200)] trait Lamp { #[derived(redact)] fn level(&self) -> u8; }",
            "#[capability(id = 200)] trait Lamp { #[observe(redact)] fn level(&self) -> u8; }",
        ),
        (
            "An unrecorded method says why.",
            r#"#[capability(id = 200)] trait Lamp { #[unrecorded("")] fn check(&mut self, row: impl FnMut(usize)); }"#,
            r#"#[capability(id = 200)] trait Lamp { #[unrecorded("a simulator's self-check")] fn check(&mut self, row: impl FnMut(usize)); }"#,
        ),
        (
            "An `impl` argument is a callback, so it is an `impl FnMut`.",
            "#[capability(id = 200)] trait Lamp { #[sink] fn show(&mut self, bytes: impl AsRef<[u8]>) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[sink] fn show(&mut self, row: impl FnMut(usize, &mut [u16])) -> bool; }",
        ),
        (
            "Every argument of a media method takes a role.",
            "#[capability(id = 200)] trait Lamp { #[media(read)] fn read(&mut self, #[at] at: u64, #[out] out: &mut [u8], tries: u8) -> bool; }",
            "#[capability(id = 200)] trait Lamp { #[media(read)] fn read(&mut self, #[at] at: u64, #[out] out: &mut [u8]) -> bool; }",
        ),
        (
            "An outside capability says why.",
            r#"#[capability(id = 200, outside = "")] trait Lamp { fn read(&mut self) -> Option<u8>; }"#,
            r#"#[capability(id = 200, outside = "a byte pipe")] trait Lamp { fn read(&mut self) -> Option<u8>; }"#,
        ),    ];
    for (why, refused, accepted) in cases {
        assert!(expanded(refused).is_err(), "{why}\naccepted: {refused}");
        if let Err(error) = expanded(accepted) {
            panic!("{why}\nrefused: {accepted}\n{error}");
        }
    }
}

#[test]
fn a_redacted_method_keeps_its_types_out_of_the_recorded_list() {
    let recorded = |secret: &str| {
        let source = format!(
            "#[capability(id = 200)] trait Lamp {{ {secret} fn secret(&self) -> Secret; #[observe] fn level(&self) -> u8; }}"
        );
        let tokens = expanded(&source).unwrap();
        let list = tokens.split("type LampRecorded =").nth(1).unwrap();
        list[..list.find(';').unwrap()].to_string()
    };
    assert!(recorded("#[observe]").contains("Secret"));
    assert!(!recorded("#[observe(redact)]").contains("Secret"));
}
