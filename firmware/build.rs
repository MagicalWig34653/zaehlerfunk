use std::{env, fs, io::Write, path::Path};

const SECRETS: &str = "../secrets.yaml";
const PAGE: &str = "../web/page.html";

fn main() {
    embuild::espidf::sysenv::output();
    println!("cargo:rerun-if-changed={SECRETS}");
    println!("cargo:rerun-if-changed={PAGE}");

    let secrets = fs::read_to_string(SECRETS).expect("copy secrets.example.yaml to secrets.yaml first");
    let value = |name: &str| {
        secrets
            .lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .map(|v| v.trim().trim_matches('"').to_owned())
            .unwrap_or_else(|| panic!("{name} is missing in secrets.yaml"))
    };
    let out = env::var("OUT_DIR").unwrap();
    // Files instead of cargo variables, which would show up in verbose build logs.
    fs::write(Path::new(&out).join("wifi_ssid"), value("wifi_ssid")).unwrap();
    fs::write(Path::new(&out).join("wifi_password"), value("wifi_password")).unwrap();

    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&fs::read(PAGE).unwrap()).unwrap();
    fs::write(Path::new(&out).join("page.html.gz"), gz.finish().unwrap()).unwrap();
}
