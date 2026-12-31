use hoshidicts::{Deinflector, Lookup, OwnedLookup, Query};
use std::{fs, path::PathBuf};

// Two stored ZIP entries, so we test the real importer without a network fixture.
fn archive() -> Vec<u8> {
    let index = r#"{"title":"Bilingual","revision":"1","format":3}"#;
    let terms = r#"[
        ["食べる","たべる","","v1",1,["eat"],1,""],
        ["行く","いく","","v5",1,["go"],2,""],
        ["cat","","","n",1,["猫"],3,""],
        ["walk","","","v",1,["歩く"],4,""],
        ["run","","","v",1,["走る"],5,""],
        ["can","","","v",1,["possible"],6,""],
        ["go","","","v",1,["行く"],7,""],
        ["child","","","",1,["子供"],8,""],
        ["alias","","","",1,[["cat",["alternative"]]],9,""],
        ["loop","","","",1,[["loop",["alternative"]]],10,""],
        ["take off","","","v_phr",1,["depart"],11,""],
        ["dog","","","n",1,["犬"],12,""]
    ]"#;
    let mut data = vec![];
    let mut central = vec![];
    for (name, body) in [("index.json", index), ("term_bank_1.json", terms)] {
        let mut header = [0u8; 26];
        header[..2].copy_from_slice(&20u16.to_le_bytes());
        let mut crc = !0u32;
        for byte in body.bytes() {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320 & (crc & 1).wrapping_neg());
            }
        }
        header[10..14].copy_from_slice(&(!crc).to_le_bytes());
        for i in [14, 18] {
            header[i..i+4].copy_from_slice(&(body.len() as u32).to_le_bytes());
        }
        header[22..24].copy_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend(b"PK\x01\x02\x14\x00");
        central.extend(header);
        central.extend([0; 10]);
        central.extend((data.len() as u32).to_le_bytes());
        central.extend(name.as_bytes());
        data.extend(b"PK\x03\x04");
        data.extend(header);
        data.extend(name.as_bytes());
        data.extend(body.as_bytes());
    }
    let offset = data.len() as u32;
    data.extend(&central);
    data.extend(b"PK\x05\x06\0\0\0\0\x02\0\x02\0");
    data.extend((central.len() as u32).to_le_bytes());
    data.extend(offset.to_le_bytes());
    data.extend([0; 2]);
    data
}

struct Fixture(PathBuf);
impl Fixture {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target")
            .join(format!("test-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("fixture.zip");
        fs::write(&zip, archive()).unwrap();
        hoshidicts::import(zip, &dir, false).unwrap();
        Self(dir)
    }

    fn query(&self) -> Query {
        let mut q = Query::new();
        q.add_term_dict(self.0.join("Bilingual")).unwrap();
        q
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn japanese_default_and_explicit_match() {
    let fixture = Fixture::new("ja");
    let default = OwnedLookup::new(fixture.query(), Deinflector::new());
    let ja = OwnedLookup::new_with_language(fixture.query(), "ja").unwrap();
    for (input, base) in [("食べました", "食べる"), ("行った", "行く")] {
        let a = default.run(input, 8, 16).unwrap();
        let b = ja.run(input, 8, 16).unwrap();
        for result in [&a, &b] {
            let first = &result.results()[0];
            assert_eq!(first.term().expression(), base);
            assert_eq!(first.matched(), input);
            assert!(!first.trace().is_empty());
        }
    }
    assert!(ja.run("WALKED",8,16).unwrap().results().is_empty());
    assert_eq!(ja.run("alias",8,16).unwrap().results()[0].term().expression(),"alias");
}

#[test]
fn english_words_and_traces() {
    let fixture = Fixture::new("en");
    let en = OwnedLookup::new_with_language(fixture.query(), "en").unwrap();
    for (input, base) in [("CATS","cat"), ("Walked","walk"), ("RUNNING","run"), ("went","go"),
        ("children","child"), ("CAN’T","can"), ("can't","can"), ("took off","take off"),
        ("children's","child"), ("dogs'","dog"), ("goin'","go")] {
        let results = en.run(input, 8, 32).unwrap();
        let hit = results.results().iter().find(|v| v.term().expression() == base)
            .unwrap_or_else(|| panic!("no {base} for {input}"));
        assert_eq!(hit.matched(), input);
        assert!(!hit.trace().is_empty(), "{input}");
    }
    for input in ["catalog", "took office", "食べました"] {
        assert!(en.run(input, 8, 32).unwrap().results().is_empty(), "{input}");
    }
}

#[test]
fn english_closing_quotes_are_boundaries_but_internal_apostrophes_are_not() {
    let fixture = Fixture::new("quotes");
    let en = OwnedLookup::new_with_language(fixture.query(), "en").unwrap();
    for input in ["cat’.", "cat' ", "'cat'", "‘cat’.", "cat’"] {
        let hits = en.run(input, 8, 32).unwrap();
        assert!(hits.results().iter().any(|r| r.matched() == "cat" && r.term().expression() == "cat"), "{input}");
    }
    for input in ["cat'like", "cat’suffix"] {
        assert!(en.run(input, 8, 3).unwrap().results().is_empty(), "{input}");
    }
}

#[test]
fn english_redirects_and_invalid_languages() {
    let fixture = Fixture::new("redirects");
    let query = fixture.query();
    let processor = Deinflector::for_language("en").unwrap();
    let en = Lookup::new(&query,&processor);
    let result = en.run("Alias",8,16).unwrap();
    assert_eq!(result.results()[0].term().expression(),"cat");
    assert_eq!(result.results()[0].term().glossaries()[0].glossary(),r#"["猫"]"#);
    assert!(en.run("loop",8,16).unwrap().results().is_empty());
    assert!(Deinflector::for_language("fr").is_err());
    assert!(Deinflector::for_language("en\0").is_err());
}
