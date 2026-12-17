use std::path::PathBuf;
use std::time::Duration;

#[test]
fn dump() {
    let mut reg = formats::Registry::new();
    formats_plant::register(&mut reg);
    let out = PathBuf::from("/tmp/plant-dump");
    let ctx = formats::Ctx::new(&out, Duration::from_secs(60)).unwrap();
    let files = std::env::var("PLANT_FILES").unwrap();
    for f in files.split(',') {
        let p = PathBuf::from(f);
        let fmt = reg.detect(&p).unwrap();
        println!("=== {f} -> {}", fmt.info().id);
        let r = fmt.inspect(&ctx, &p, &serde_json::json!({})).unwrap();
        println!("{}", serde_json::to_string_pretty(&r.summary).unwrap());
        let r = fmt.render(&ctx, &p, &serde_json::json!({})).unwrap();
        println!("{}", serde_json::to_string(&r.summary).unwrap());
        for o in r.outputs {
            println!("{}", o.path.display());
        }
    }
}
