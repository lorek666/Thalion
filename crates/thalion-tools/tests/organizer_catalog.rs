use thalion_tools::{ToolRegistry, register_organizer_tools};

#[test]
fn first_folder_task_can_only_list_names_and_request_moves() {
    let home = tempfile::tempdir().unwrap();
    let mut registry = ToolRegistry::at(home.path());
    register_organizer_tools(&mut registry).unwrap();
    let tools = registry.schemas("selected");
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["list_dir", "move_files"]
    );
}
