//! Synthetic CRM in a separate database. No production service or credentials.
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};
use toma::{Error, Result, Scope, WriteContext, WriteTool, async_trait};

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUp {
    pub customer_id: i64,
}

pub struct Orders(PathBuf);

impl Orders {
    /// Bootstrap only the local demonstration database before serving requests.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db = Connection::open(path.as_ref()).map_err(|_| Error::Tool)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS orders (
            id INTEGER PRIMARY KEY,
            operation_id TEXT NOT NULL UNIQUE,
            customer_id INTEGER NOT NULL
        );",
        )
        .map_err(|_| Error::Tool)?;
        Ok(Self(path.as_ref().to_owned()))
    }

    async fn request(
        &self,
        context: WriteContext<'_>,
        input: FollowUp,
        create: bool,
    ) -> Result<Option<String>> {
        // The business boundary independently checks the authenticated owner.
        if !self.authorize(context.scope, &input) {
            return Err(Error::Denied);
        }
        let operation = context.operation_id.to_string();
        let path = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut db = Connection::open(path).map_err(|_| Error::Tool)?;
            let tx = db.transaction().map_err(|_| Error::Tool)?;
            if create {
                tx.execute(
                    "INSERT INTO orders(operation_id,customer_id) VALUES(?1,?2)
                    ON CONFLICT(operation_id) DO NOTHING",
                    params![operation, input.customer_id],
                )
                .map_err(|_| Error::Tool)?;
            }
            let order: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT id,customer_id FROM orders WHERE operation_id=?1",
                    [operation],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|_| Error::Tool)?;
            let receipt = match order {
                Some((id, customer)) if customer == input.customer_id => {
                    Some(format!("order-{id}"))
                }
                Some(_) => return Err(Error::Conflict),
                None => None,
            };
            tx.commit().map_err(|_| Error::Tool)?;
            Ok(receipt)
        })
        .await
        .map_err(|_| Error::Tool)?
    }
}

#[async_trait]
impl WriteTool for Orders {
    type Input = FollowUp;
    fn name(&self) -> &str {
        "follow_up"
    }
    fn version(&self) -> &str {
        "v1"
    }
    fn authorize(&self, scope: &Scope, input: &FollowUp) -> bool {
        scope.tenant == "demo" && scope.subject == "sales" && matches!(input.customer_id, 7 | 8)
    }
    async fn write(&self, context: WriteContext<'_>, input: FollowUp) -> Result<String> {
        self.request(context, input, true).await?.ok_or(Error::Tool)
    }
    async fn lookup(&self, context: WriteContext<'_>, input: FollowUp) -> Result<Option<String>> {
        self.request(context, input, false).await
    }
}
