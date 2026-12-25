use super::*;

#[test]
fn each_report_replaces_the_controls_saved_for_its_pane() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    for controls in [json!(["cancel"]), json!(["answer", "cancel"]), json!(null)] {
        let input = json!({"session_id": "s", "controls": controls});
        let process = Process {
            transport: transport(&input, None),
            ..process(100)
        };
        let tx = store.write()?;
        let report = parse(Runtime::Claude, &input)?;
        record(&tx, "b", Runtime::Claude, &report, &process)?;
        tx.commit()?;
        let saved: Option<Value> = store.conn().query_row(
            "SELECT transport -> '$.controls' FROM occupant WHERE block_lineage = 'b'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(saved.unwrap_or_default(), controls);
    }
    Ok(())
}

#[test]
fn only_an_integration_that_says_so_steers() {
    assert_eq!(transport(&json!({"steers": true}), None)["steers"], true);
    for input in [json!({}), json!({"steers": "yes"})] {
        assert!(!transport(&input, None).contains_key("steers"));
    }
}
