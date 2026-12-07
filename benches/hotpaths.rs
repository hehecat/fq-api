use fq_api::crypto::html_to_text;
use fq_api::fontmap::{FontMapStore, ZhalInfo};
use fq_api::sign::{encrypt_argus, sign_headers, ArgusOpts};
use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

fn run_bench<F, T>(name: &str, iters: usize, runs: usize, mut f: F, mut verify: impl FnMut(&T) -> bool)
where
    F: FnMut() -> T,
{
    // Warmup
    let warm = f();
    assert!(verify(&warm), "{name}: warmup verification failed");
    black_box(warm);

    let mut samples_ns = Vec::with_capacity(runs);
    let mut errors = 0usize;
    for _ in 0..runs {
        let start = Instant::now();
        let mut last = None;
        for _ in 0..iters {
            let out = black_box(f());
            last = Some(out);
        }
        let elapsed = start.elapsed();
        if let Some(ref val) = last {
            if !verify(val) {
                errors += 1;
            }
        }
        samples_ns.push(elapsed.as_nanos() as f64 / iters as f64);
    }
    samples_ns.sort_by(|a, b| a.total_cmp(b));
    let median = samples_ns[runs / 2];
    let min = samples_ns[0];
    let max = samples_ns[runs - 1];
    println!(
        "{name:<24} median={median:>10.1} ns/op  min={min:>10.1}  max={max:>10.1}  iters={iters}  runs={runs}  errors={errors}"
    );
}

fn main() {
    let runs = 7;

    // 1. html_to_text on realistic ~3KB chapter HTML
    let mut html = String::from("<article><h1>第1章 <span>暴雨将至</span></h1>");
    for i in 0..40 {
        html.push_str(&format!(
            "<p data-idx=\"{i}\">陈伶站在雨幕中，看着远处的灯火&nbsp;&amp;&nbsp;霓虹。<br/>这是第{i}段正文内容，包含&lt;特殊符号&gt;和一些标点。</p>\n\n\n"
        ));
    }
    html.push_str("</article>");

    run_bench(
        "html_to_text",
        500,
        runs,
        || html_to_text(black_box(&html)),
        |out| out.starts_with("第1章 暴雨将至\n\n") && out.contains("陈伶站在雨幕中") && !out.contains("<p"),
    );

    // 2. FontMapStore::decode_optional across 10 books x 5 fields = 50 calls
    let store = FontMapStore::with_dir(PathBuf::from("font_maps"));
    let zhal = ZhalInfo::parse(
        "k=DNMrHsV173Pd4pgy;f=c207f68a84deae3;d1=lf6-awef.bytetos.com;d2=lf3-awef.bytetos.com",
    )
    .expect("valid zhal");
    // Prime disk load so we measure steady-state request cost
    let _ = store.load_font(&zhal.font_id).expect("load font map");
    let fields: Vec<String> = (0..10)
        .flat_map(|_| {
            vec![
                "\u{e4d5}\u{e520}\u{e474}戏\u{e460}".to_string(),
                "三九音域".to_string(),
                "\u{e4d5}\u{e520}\u{e474}戏\u{e460}，这是一段包含混淆字\u{e4d5}\u{e520}\u{e474}的简介文本，用于测试搜索结果批解码性能。".to_string(),
                "都市高武".to_string(),
                "第\u{e4d5}章 戏\u{e460}降临".to_string(),
            ]
        })
        .collect();

    run_bench(
        "font_decode_search_10x5",
        1000,
        runs,
        || {
            let mut decoded_count = 0usize;
            for f in &fields {
                let (out, used) = store.decode_optional(Some(&zhal), black_box(f));
                if used {
                    decoded_count += out.len();
                }
            }
            decoded_count
        },
        |&bytes| bytes > 0,
    );

    // 3. sign_headers (X-Khronos + X-Ladon + X-Helios + X-Argus)
    let query = "iid=3225306743968585&device_id=3225306743964489&ac=wifi&channel=43536163a&aid=1967&app_name=novelapp&version_code=73733&version_name=7.3.7.33&device_platform=android&os=android&ssmix=a&device_type=P30&device_brand=HUAWEI&language=zh&os_api=31&os_version=12&manifest_version_code=73733&resolution=1280*720&dpi=240&update_version_code=73733&_rticket=1764500000000&host_abi=arm64-v8a&cdid=cb827eb9-0fdf-4977-a94f-a8439c9328e3&openudid=0123456789abcdef&compliance_status=1";
    let opts = ArgusOpts {
        version_name: "7.3.7.33",
        device_type: "P30",
        os_version: "12",
        rand_val: 123456789,
    };
    let ref_argus = encrypt_argus("iid=1&device_id=2", 1764500000, "2", &opts);
    assert_eq!(
        ref_argus,
        "8oH09jiLS6l+kzSlpIAgMqnTdJ2HQQFeBsgN2LMy3/87RqDNHuYraZktW5SE28oXxw62nkQDKU5cgnV5LNDbccjg02WDdrcaM9l04aGcT4rG6+lXO2iOk9f1e/YZoXM7I1RULFttfVMZPvldIGIkkl/yLbegZW+37UWc3tLk+zyIC3Zjb2ZW3OjoxJEiOFOGHbsijzuXu4gNFoy9WoJtfObOzDXd1cOmcO/BXQAgEceCfQ=="
    );

    run_bench(
        "sign_headers",
        5000,
        runs,
        || sign_headers(black_box(query), black_box("3225306743964489"), &opts, 1764500000),
        |hdrs| hdrs.len() == 4 && hdrs.iter().all(|(_, v)| !v.is_empty()),
    );
}
