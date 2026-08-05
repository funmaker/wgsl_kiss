use std::ffi::OsStr;

pub const SNAPSHOTS_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/snapshots");

#[test]
fn build_snapshots() {
	let t = trybuild::TestCases::new();
	
	for entry in std::fs::read_dir(SNAPSHOTS_PATH).unwrap() {
		let path = entry.unwrap().path();
		if path.extension().and_then(OsStr::to_str) != Some("rs") {
			continue;
		}
		
		t.pass(path.canonicalize().unwrap());
	}
}
