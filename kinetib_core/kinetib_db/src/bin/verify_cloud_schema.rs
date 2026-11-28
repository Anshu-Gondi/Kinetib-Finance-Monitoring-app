//! Read-only verification of the deployed Kinetib CloudSync schema.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{env, error::Error, str::FromStr, time::Duration};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let _ = dotenvy::dotenv();

    let database_url = env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;

    if database_url.trim().is_empty() || database_url.trim() != database_url {
        return Err("DATABASE_URL is empty or contains surrounding whitespace".into());
    }

    let options = PgConnectOptions::from_str(&database_url)
        .map_err(|_| "Invalid PostgreSQL connection configuration")?
        .statement_cache_capacity(0);

    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(30))
        .connect_with(options)
        .await?;

    let (database, role): (String, String) =
        sqlx::query_as("SELECT current_database(), current_user")
            .fetch_one(&pool)
            .await?;

    println!("Kinetib Cloud Schema Verification");
    println!("Database: {database}");
    println!("Execution role: {role}");

    match kinetib_db::verify_cloud_schema(&pool).await? {
        true => {
            println!("PASS: Required CloudSync tables and columns exist.");
        }
        false => {
            eprintln!("FAIL: Required CloudSync schema is incomplete.");
            pool.close().await;
            std::process::exit(1);
        }
    }

    pool.close().await;
    Ok(())
}
