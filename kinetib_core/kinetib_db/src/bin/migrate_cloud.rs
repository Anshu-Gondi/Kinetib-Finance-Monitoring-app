//! Explicit deployment entry point for Kinetib PostgreSQL migrations.
//!
//! This executable exclusively reads MIGRATOR_DATABASE_URL.
//! It never falls back to the application DATABASE_URL.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{env, error::Error, io, str::FromStr, time::Duration};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let _ = dotenvy::dotenv();

    let args: Vec<String> = env::args().skip(1).collect();

    if args.len() != 1 || args[0] != "--apply" {
        eprintln!("Usage: migrate_cloud --apply");
        eprintln!("Refusing to execute migrations without explicit --apply.");
        std::process::exit(2);
    }

    let database_url = env::var("MIGRATOR_DATABASE_URL").map_err(|_| {
        io::Error::new(io::ErrorKind::NotFound, "MIGRATOR_DATABASE_URL is required")
    })?;

    if database_url.trim().is_empty() || database_url.trim() != database_url {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "MIGRATOR_DATABASE_URL is empty or contains surrounding whitespace",
        )
        .into());
    }

    let connect_options = PgConnectOptions::from_str(&database_url)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "MIGRATOR_DATABASE_URL is not a valid PostgreSQL connection string",
            )
        })?
        .statement_cache_capacity(0);

    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(30))
        .connect_with(connect_options)
        .await?;

    let (database, role): (String, String) =
        sqlx::query_as("SELECT current_database(), current_user")
            .fetch_one(&pool)
            .await?;

    println!("Kinetib Cloud Migration");
    println!("Target database: {database}");
    println!("Execution role: {role}");
    println!("Applying embedded SQLx migrations...");

    MIGRATOR.run(&pool).await?;

    pool.close().await;

    println!("Cloud migrations completed successfully.");
    Ok(())
}
