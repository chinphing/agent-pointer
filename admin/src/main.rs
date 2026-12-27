//! Pointer 企业控制面进程。
//!
//! 启动顺序收在 [`pointer_admin::boot`] 里，开源版与私有版共用同一份 ——
//! 这里只负责解析命令行和配置。

use anyhow::{Context, Result};

use pointer_admin::boot::Boot;
use pointer_admin::config::AdminConfig;
use pointer_admin::db::AdminStore;
use pointer_admin::schema::DEFAULT_TENANT;
use pointer_admin::seed;

/// 显式线程池：默认 worker 16 / 阻塞池 64（`POINTER_ADMIN_WORKERS` /
/// `POINTER_ADMIN_BLOCKING_THREADS`）。`#[tokio::main]` 的默认值是 CPU 核数，
/// 小机器上被同步 IO 占死就连健康检查都要排队。
fn main() -> Result<()> {
    pointer_admin::boot::init_logging();

    // `.env` 只补空缺：systemd / shell 注入的变量优先。
    pointer_admin::config::load_env_file();

    let config = AdminConfig::from_env();

    let rt = pointer_contract::runtime::build_multi_thread(
        pointer_contract::runtime::RuntimeTuning {
            workers: config.workers,
            blocking_threads: config.blocking_threads,
        },
        "pointer-admin-worker",
        None,
    )
    .map_err(|e| anyhow::anyhow!("tokio runtime build failed: {e}"))?;
    log::info!(
        "线程池：workers={} blocking_threads={} request_timeout={}s",
        config.workers,
        config.blocking_threads,
        config.request_timeout_secs
    );
    rt.block_on(run(config))
}

async fn run(config: AdminConfig) -> Result<()> {
    // `pointer-admin seed` —— 装一遍内置服务商（qwen / deepseek / 豆包）与默认档位。
    // 幂等：已存在的 slug 跳过，不覆盖管理员改过的配置。
    if std::env::args().any(|a| a == "seed") {
        let store = AdminStore::connect(&config.db_url())
            .await
            .context("连接控制面数据库失败")?;
        let report = seed::seed(&store, DEFAULT_TENANT).await?;
        println!(
            "服务商：新建 {} 个，跳过 {} 个；模型新建 {} 个；档位映射：{}",
            report.providers_created,
            report.providers_skipped,
            report.models_created,
            if report.tier_created { "已建" } else { "已存在" }
        );
        return Ok(());
    }

    // `pointer-admin backfill-avatars` —— 显式回填技能 / 插件 / 连接器版本头像
    // （幂等，可重复执行）。
    // 正常启动时 `Boot::serve` 也会在后台自动跑一遍；这个子命令用于运维手动触发。
    if std::env::args().any(|a| a == "backfill-avatars") {
        let store = AdminStore::connect(&config.db_url())
            .await
            .context("连接控制面数据库失败")?;
        let report = pointer_admin::versions::backfill_avatars(&store, &config.data_dir).await?;
        println!(
            "资源头像：扫描 {} 个版本，写入 {}，跳过 {}，失败 {}",
            report.scanned, report.written, report.skipped, report.failed
        );
        return Ok(());
    }

    // `pointer-admin backfill-previews` —— 显式回填插件详情预览（幂等，可重复执行）。
    // 正常启动时 `Boot::serve` 也会同步跑一遍；这个子命令用于运维手动触发。
    if std::env::args().any(|a| a == "backfill-previews") {
        let store = AdminStore::connect(&config.db_url())
            .await
            .context("连接控制面数据库失败")?;
        let report =
            pointer_admin::versions::backfill_plugin_previews(&store, &config.data_dir).await?;
        println!(
            "插件详情预览：扫描 {} 个版本，写入 {}，跳过 {}，失败 {}",
            report.scanned, report.written, report.skipped, report.failed
        );
        return Ok(());
    }

    let boot = Boot::new(config);
    let store = boot.prepare().await?;
    boot.serve(store).await
}
