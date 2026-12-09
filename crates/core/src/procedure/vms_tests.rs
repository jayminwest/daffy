use super::*;

fn vm(name: &str, tags: &[&str]) -> Listed {
    Listed { name: name.into(), tags: tags.iter().map(|t| (*t).to_owned()).collect() }
}

#[test]
fn a_name_reads_back_only_in_its_exact_form() {
    let name = vm_name("daffy-fleet", RunId(12), 3);
    assert_eq!(name, "daffy-fleet-r12-pass3");
    assert_eq!(parse_name("daffy-fleet", &name), Some((RunId(12), 3)));
    for other in [
        "daffy-fleet-r012-pass3",
        "daffy-fleet-r12-pass3x",
        "daffy-fleet-r12-pass",
        "daffy-fleet-r-pass3",
        "daffy-fleet-rx-pass3",
        "other-r12-pass3",
        "daffy-fleet2-r12-pass3",
        "daffy-fleet-r12-pass3-pass4",
        "daffy-fleet-r99999999999999999999999-pass1",
    ] {
        assert_eq!(parse_name("daffy-fleet", other), None, "{other}");
    }
}

#[test]
fn ls_reads_names_and_tags_in_each_shape() {
    let text = r#"{"vms": [
        {"vm_name": "a", "status": "running", "tags": ["daffy-proc", "x"]},
        {"name": "b", "tags": "tag:daffy-proc, y"},
        {"name": "c", "tag": "daffy-proc"},
        {"name": "d"},
        {"status": "nameless"}
    ]}"#;
    assert_eq!(
        listed(text).unwrap(),
        vec![
            vm("a", &["daffy-proc", "x"]),
            vm("b", &["daffy-proc", "y"]),
            vm("c", &["daffy-proc"]),
            vm("d", &[]),
        ]
    );
    assert_eq!(listed(r#"[{"name": "e", "tags": []}]"#).unwrap(), vec![vm("e", &[])]);
    assert!(listed("nope").unwrap_err().contains("not JSON"));
    assert!(listed(r#"{"n": 1}"#).unwrap_err().contains("no list"));
}

#[test]
fn new_tags_the_vm_and_pins_the_build() {
    let mut v = NewVm {
        name: "f-r1-pass1",
        image: "ghcr.io/o/daffy-proc",
        build: "0123456789ab",
        registry_auth: Some("u:tok"),
        size: &VmSize::default_size(),
    };
    assert_eq!(
        new_command(&v).unwrap(),
        "new --name f-r1-pass1 --image ghcr.io/o/daffy-proc:0123456789ab --registry-auth u:tok --tag daffy-proc"
    );
    v.registry_auth = None;
    assert_eq!(
        new_command(&v).unwrap(),
        "new --name f-r1-pass1 --image ghcr.io/o/daffy-proc:0123456789ab --tag daffy-proc"
    );
    v.registry_auth = Some("u:tok rm pm");
    let e = new_command(&v).unwrap_err();
    assert!(e.contains("credential") && !e.contains("rm pm"), "{e}");
    v.registry_auth = None;
    let large = VmSize::parse("large:cpu=4:memory=8GB:disk=40G").unwrap();
    v.size = &large;
    assert_eq!(
        new_command(&v).unwrap(),
        "new --name f-r1-pass1 --image ghcr.io/o/daffy-proc:0123456789ab --cpu 4 --memory 8GB --disk 40G --tag daffy-proc"
    );
    let small = VmSize::parse("small:memory=2").unwrap();
    v.size = &small;
    assert_eq!(
        new_command(&v).unwrap(),
        "new --name f-r1-pass1 --image ghcr.io/o/daffy-proc:0123456789ab --memory 2 --tag daffy-proc"
    );
    v.image = "img --tag x";
    assert!(new_command(&v).unwrap_err().contains("image"));
    v.image = "";
    assert!(new_command(&v).unwrap_err().contains("image"));
    assert_eq!(rm_command("f-r1-pass1"), "rm f-r1-pass1");
}

#[test]
fn a_size_names_exe_devs_cpu_memory_and_disk_flags() {
    assert_eq!(VmSize::parse("default").unwrap(), VmSize::default_size());
    let s = VmSize::parse("big-1:disk=50GB:cpu=8").unwrap();
    assert_eq!(
        (s.name.as_str(), s.cpu, s.memory, s.disk.as_deref()),
        ("big-1", Some(8), None, Some("50GB"))
    );
    for bad in [
        "",
        "Big",
        "a b",
        "big:size=2",
        "big:cpu",
        "big:cpu=0",
        "big:cpu=two",
        "big:cpu=+2",
        "big:memory=8TB",
        "big:memory=0GB",
        "big:disk=GB",
        "big:cpu=2:cpu=4",
    ] {
        assert!(VmSize::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_sweep_removes_only_tagged_vms_of_its_form_with_no_live_pass() {
    let listed = vec![
        vm("f-r1-pass1", &["daffy-proc"]),
        vm("f-r1-pass2", &["daffy-proc"]),
        vm("f-r2-pass1", &["daffy-proc"]),
        vm("f-r3-pass1", &["daffy-agent"]),
        vm("pm", &["daffy-proc"]),
        vm("g-r4-pass1", &["daffy-proc"]),
    ];
    let live = BTreeSet::from([(RunId(1), 2), (RunId(9), 1)]);
    let doomed = sweep("f", &listed, &live);
    assert_eq!(
        doomed,
        vec![
            Doomed { vm: "f-r1-pass1".into(), run: RunId(1), pass: 1 },
            Doomed { vm: "f-r2-pass1".into(), run: RunId(2), pass: 1 },
        ]
    );
    assert_eq!(unlisted("f", &listed, &live), vec![(RunId(9), 1)]);
}
