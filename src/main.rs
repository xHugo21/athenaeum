fn main() -> rusqlite::Result<()> {
    athenaeum::db::startup(&athenaeum::config::db_path())?;
    Ok(())
}
