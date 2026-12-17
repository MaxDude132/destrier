//! Tables kept in Redis, run by the runtime (`runtime/redis_tables.c`).
//!
//! Redis runs no queries, so its driver runs the statements' SQL itself,
//! as MongoDB's does: the statements, the schema's description (what the
//! driver enforces: defaults, references, unique keys) and the commands of
//! creating and migrating are those of the `mongo` backend, which the
//! driver reads as far as they concern Redis. Views, triggers and raw SQL
//! are not Redis's.

use super::{Backend, Mongo, excluded, unsupported};
use crate::sql::analyze::Kind;
use crate::sql::migrate::Change;
use crate::sql::schema::Schema;

pub struct Redis;

impl Backend for Redis {
    fn driver(&self) -> &'static str {
        "redis"
    }

    fn runs_sql(&self) -> bool {
        false
    }

    fn title(&self) -> &'static str {
        "Redis"
    }

    fn column_type(&self, kind: Kind) -> String {
        Mongo.column_type(kind)
    }

    fn id_column(&self) -> &'static str {
        Mongo.id_column()
    }

    fn create_trigger(&self, _schema: &Schema, _trigger: usize) -> Vec<String> {
        Vec::new()
    }

    fn drop_trigger(&self, _schema: &Schema, _trigger: usize) -> Vec<String> {
        Vec::new()
    }

    fn view_statements(&self, _schema: &Schema) -> Vec<String> {
        Vec::new()
    }

    fn drop_views_and_triggers(&self, _schema: &Schema) -> Vec<String> {
        Vec::new()
    }

    fn creation(&self, schema: &Schema, order: &[usize]) -> Vec<String> {
        if let Some(reason) = unsupported(schema, self.title()) {
            return vec![excluded(&reason)];
        }
        Mongo.creation(schema, order)
    }

    fn create_table(&self, schema: &Schema, index: usize) -> String {
        Mongo.create_table(schema, index)
    }

    fn migration(&self, change: &Change) -> Vec<String> {
        Mongo.migration(change)
    }

    fn catalog_check(&self, schema: &Schema) -> Option<(String, String)> {
        Mongo.catalog_check(schema)
    }
}
