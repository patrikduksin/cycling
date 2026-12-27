use contract::{CompileSession, PortCompiled};
use exact_apple_tool::build::{delivery, fixed_answers};
use std::{env, fs, path::Path};

fn compile(baseline: &Path, out: &Path) -> Result<(), String> {
    let source = Path::new("app.contract")
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let errors = |list: Vec<contract::CompileError>| {
        list.into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let compiled = CompileSession::new()
        .compile_path_ported_for_target(&source, "ios")
        .map_err(errors)?;
    let PortCompiled::Ordinary(plan, map) = compiled else {
        return Err("Collections need a native build".into());
    };
    contract::check_plan_target(&plan, "ios", Some(&map), &source).map_err(errors)?;
    let app = map.compiled_app_root();
    let mut plan = fixed_answers(app, plan)?;
    exact_apple_tool::admit::select_scroll_views(&mut plan, &map);
    exact_apple_tool::admit_ios_plan(&plan, app, false).map_err(|v| {
        v.into_iter()
            .map(|r| r.message)
            .collect::<Vec<_>>()
            .join("\n")
    })?;

    let links = fs::read(baseline.join(delivery::EXPRESSION_RECORD)).map_err(|e| e.to_string())?;
    let host: delivery::BuildRecord = serde_json::from_slice(&links).map_err(|e| e.to_string())?;
    let mut missing = host.missing_kinds(&plan)?;
    let config = fs::read(baseline.join("VANA.app/delivery.json")).map_err(|e| e.to_string())?;
    let config: serde_json::Value = serde_json::from_slice(&config).map_err(|e| e.to_string())?;
    let capabilities = config["linked_capabilities"]
        .as_array()
        .ok_or("Missing iOS capabilities")?;
    missing.extend(delivery::ios_needs(&plan).into_iter().filter(|need| {
        !capabilities
            .iter()
            .any(|linked| linked.as_str() == Some(need.as_str()))
    }));
    host.each_missing(&plan, |offset| {
        missing.push(format!("expression at {offset}"))
    })?;
    host.each_missing_style(&plan, |key, _| missing.push(key.to_string()))?;
    if !missing.is_empty() {
        missing.sort();
        missing.dedup();
        return Err(format!(
            "New native build needed for {}",
            missing.join(", ")
        ));
    }
    let vectors = exact_apple_stamp::vectors::bake(&plan)?;
    fs::write(out.join("vectors.bin"), vectors).map_err(|e| e.to_string())?;
    fs::write(out.join("hello.plan"), plan.encode()).map_err(|e| e.to_string())
}

fn main() {
    let mut args = env::args_os().skip(1);
    let baseline = args.next().expect("iOS baseline directory");
    let out = args.next().expect("output directory");
    if let Err(reason) = compile(Path::new(&baseline), Path::new(&out)) {
        eprintln!("{reason}");
        std::process::exit(1);
    }
}
