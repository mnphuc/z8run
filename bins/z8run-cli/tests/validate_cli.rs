use std::{fs, path::PathBuf, process::Command};

use z8run_core::{
    flow::{Edge, Flow},
    node::{Node, PortType},
};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn validate_exit_code_rejects_malformed_cyclic_and_dangling_graphs() {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("z8validate-{}", Flow::new("fixture ID").id)));
    fs::create_dir(&scratch.0).unwrap();
    let file = scratch.0.join("flow.json");
    let run = |contents: &[u8]| {
        fs::write(&file, contents).unwrap();
        Command::new(env!("CARGO_BIN_EXE_z8run"))
            .current_dir(&scratch.0)
            .arg("validate")
            .arg(&file)
            .output()
            .unwrap()
    };

    let mut flow = Flow::new("Validate fixture");
    let a = Node::new("A", "function")
        .with_input("input", PortType::Any)
        .with_output("output", PortType::Any);
    let b = Node::new("B", "function")
        .with_input("input", PortType::Any)
        .with_output("output", PortType::Any);
    let (a_id, b_id) = (a.id, b.id);
    flow.add_node(a);
    flow.add_node(b);
    flow.connect(a_id, "output", b_id, "input").unwrap();
    assert!(run(&serde_json::to_vec(&flow).unwrap()).status.success());
    assert!(!run(b"{ not valid").status.success());
    flow.connect(b_id, "output", a_id, "input").unwrap();
    let cycle = run(&serde_json::to_vec(&flow).unwrap());
    assert!(!cycle.status.success());
    assert!(String::from_utf8_lossy(&cycle.stderr).contains("cycle"));
    flow.edges.pop();
    flow.edges.push(Edge::new(
        a_id,
        "output",
        Flow::new("fixture ID").id,
        "input",
    ));
    assert!(!run(&serde_json::to_vec(&flow).unwrap()).status.success());
    flow.edges.pop();
    flow.edges
        .push(Edge::new(a_id, "nonexistent", b_id, "input"));
    assert!(!run(&serde_json::to_vec(&flow).unwrap()).status.success());
}
