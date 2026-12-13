use laravel::db::Connection;

/// laravel/telescope's `telescope_entries`, `telescope_entries_tags`, and `telescope_monitoring`,
/// on the connection `TELESCOPE_DB_CONNECTION` names, or the one the migrations run on.
pub async fn migrate(connection: &Connection) -> laravel::Result<()> {
    let name = laravel::config()
        .get::<crate::TelescopeConfig>()
        .map(|config| config.connection.clone())
        .unwrap_or_default();
    let named;
    let connection = if name.is_empty() {
        connection
    } else {
        named = laravel::db::connection(&name)?;
        &named
    };
    let schema = connection.schema();
    // A database shared with a PHP application has the tables already, from its own migration.
    if schema.has_table("telescope_entries").await? {
        return Ok(());
    }

    connection
        .schema()
        .create("telescope_entries", |table| {
            table.big_increments("sequence");
            table.uuid("uuid");
            table.uuid("batch_id");
            table.string("family_hash").nullable();
            table.boolean("should_display_on_index").default(true);
            table.string("type").length(20);
            table.long_text("content");
            table.timestamp("created_at").nullable();

            table.unique(["uuid"]);
            table.index(["batch_id"]);
            table.index(["family_hash"]);
            table.index(["created_at"]);
            table.index(["type", "should_display_on_index"]);
        })
        .await?;

    connection
        .schema()
        .create("telescope_entries_tags", |table| {
            table.uuid("entry_uuid");
            table.string("tag");

            table.primary(["entry_uuid", "tag"]);
            table.index(["tag"]);

            table
                .foreign(["entry_uuid"])
                .references("telescope_entries", ["uuid"])
                .cascade_on_delete();
        })
        .await?;

    connection
        .schema()
        .create("telescope_monitoring", |table| {
            table.string("tag").primary();
        })
        .await
}
