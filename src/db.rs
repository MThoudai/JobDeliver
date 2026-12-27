//! db.rs —— 轻量 SQLite 多平台岗位去重与配置数据库
//!
//! 面向未来多招聘平台扩展（platform 字段区分 'boss' / 'zhilian' / '51job' / 'liepin' 等）：
//! - jobs 表使用 UNIQUE(platform, job_key) 唯一索引：
//!   采集阶段直接 INSERT OR IGNORE，历史已投递与队列内岗位瞬间去重，并精确返回本次真正新增的新岗位数；
//! - kv_store 表保存配置（含自定义城市列表），避免散落多个 JSON 文件。

use crate::config::{DeliverConfig, JobItem, dedup_key, decode_boss_salary};
use chrono::Local;
use rusqlite::{Connection, params};
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;

pub const PLATFORM_BOSS: &str = "boss";
#[allow(dead_code)]
pub const PLATFORM_LIEPIN: &str = "liepin";
#[allow(dead_code)]
pub const PLATFORM_SHIXISENG: &str = "shixiseng";

#[derive(Debug, Clone, Serialize)]
pub struct JobRow {
    pub id: i64,
    pub bucket: String,
    pub area: String,
    pub url: String,
    pub title: String,
    pub cohort_hint: String,
    pub company: String,
    pub salary: String,
    pub city_code: String,
    pub keyword: String,
    pub collected_at: String,
    pub delivered_at: Option<String>,
    pub fail_count: i64,
}

pub struct JobDb {
    conn: Mutex<Connection>,
}

impl JobDb {
    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("打开 SQLite 数据库失败: {}", e))?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;

            CREATE TABLE IF NOT EXISTS jobs (
                id            INTEGER PRIMARY KEY AUTOINCREMENT,
                platform      TEXT NOT NULL,
                job_key       TEXT NOT NULL,
                url           TEXT NOT NULL,
                title         TEXT NOT NULL,
                company       TEXT NOT NULL DEFAULT '',
                salary        TEXT NOT NULL DEFAULT '',
                area          TEXT NOT NULL DEFAULT '',
                city_code     TEXT NOT NULL DEFAULT '',
                keyword       TEXT NOT NULL DEFAULT '',
                status        TEXT NOT NULL DEFAULT 'pending',
                collected_at  TEXT NOT NULL,
                delivered_at  TEXT,
                fail_count    INTEGER NOT NULL DEFAULT 0,
                UNIQUE(platform, job_key)
            );
            CREATE INDEX IF NOT EXISTS idx_jobs_platform_status ON jobs(platform, status);

            CREATE TABLE IF NOT EXISTS company_rules (
                word TEXT PRIMARY KEY COLLATE NOCASE
            );
            CREATE TEMP VIEW queue AS
                SELECT jobs.*, CASE
                    WHEN status != 'pending' THEN status
                    WHEN EXISTS (SELECT 1 FROM company_rules WHERE instr(lower(company),lower(word))>0)
                    THEN 'blocked' ELSE 'pending' END AS bucket
                FROM jobs;
            CREATE TABLE IF NOT EXISTS kv_store (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )
        .map_err(|e| format!("初始化数据库表失败: {}", e))?;

        // 兼容旧版数据库：自动补充 fail_count 列（已存在时忽略错误）
        let _ = conn.execute(
            "ALTER TABLE jobs ADD COLUMN fail_count INTEGER NOT NULL DEFAULT 0",
            [],
        );

        let count: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('jobs') WHERE name='cohort_hint'",
            [], |r| r.get(0)).map_err(|e| e.to_string())?;
        if count == 0 {
            conn.execute("ALTER TABLE jobs ADD COLUMN cohort_hint TEXT NOT NULL DEFAULT ''", [])
                .map_err(|e| e.to_string())?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 兼容迁移旧版 JSON 中的已投递去重记录（仅在首次运行时静默导入）
    pub fn migrate_legacy_delivered(&self, legacy_json_path: &Path) {
        if !legacy_json_path.is_file() {
            return;
        }
        let Ok(raw) = std::fs::read_to_string(legacy_json_path) else {
            return;
        };
        let Ok(urls) = serde_json::from_str::<Vec<String>>(&raw) else {
            return;
        };
        if urls.is_empty() {
            return;
        }
        let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        if let Ok(mut conn) = self.conn.lock()
            && let Ok(tx) = conn.transaction()
        {
            for url in urls {
                let key = dedup_key(&url);
                let _ = tx.execute(
                    "INSERT OR IGNORE INTO jobs (platform, job_key, url, title, status, collected_at, delivered_at)
                     VALUES (?1, ?2, ?3, '(历史已投递)', 'delivered', ?4, ?4)",
                    params![PLATFORM_BOSS, key, url, now],
                );
            }
            let _ = tx.commit();
        }
    }

    /// 批量写入新采集的岗位，依赖 UNIQUE(platform, job_key) 自动过滤历史已投递与重复项，
    /// 返回本次真正新增进数据库的新岗位条数。
    pub fn insert_collected_jobs(&self, platform: &str, items: &[JobItem]) -> Result<usize, String> {
        let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let mut conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut inserted = 0usize;

        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR IGNORE INTO jobs
                     (platform, job_key, url, title, company, salary, area, city_code, keyword, status, collected_at, cohort_hint)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?11)",
                )
                .map_err(|e| e.to_string())?;

            for item in items {
                let key = dedup_key(&item.url);
                let clean_salary = decode_boss_salary(&item.salary);
                let changed = stmt
                    .execute(params![
                        platform,
                        key,
                        item.url,
                        item.title,
                        item.company,
                        clean_salary,
                        item.area,
                        item.city_code,
                        item.keyword,
                        now,
                        item.cohort_hint
                    ])
                    .map_err(|e| e.to_string())?;
                if changed == 0 && !item.cohort_hint.is_empty() {
                    tx.execute("UPDATE jobs SET cohort_hint=?1 WHERE platform=?2 AND job_key=?3 AND status!='delivered'",
                        params![item.cohort_hint,platform,key]).map_err(|e|e.to_string())?;
                }
                if changed > 0 {
                    inserted += 1;
                }
            }
        }

        tx.commit().map_err(|e| e.to_string())?;
        Ok(inserted)
    }

    /// 取出指定平台所有待投递（status = 'pending'）的岗位
    pub fn selected_jobs(&self, platform: &str, ids: &[i64]) -> Result<Vec<JobItem>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT url, title, company, salary, area, city_code, keyword, cohort_hint
                 FROM queue
                 WHERE platform = ?1 AND bucket = 'pending' AND id IN (SELECT value FROM json_each(?2))
                 ORDER BY id ASC",
            )
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![platform, serde_json::json!(ids).to_string()], |row| {
                let raw_salary: String = row.get(3)?;
                Ok(JobItem {
                    url: row.get(0)?,
                    title: row.get(1)?,
                    company: row.get(2)?,
                    salary: decode_boss_salary(&raw_salary),
                    area: row.get(4)?,
                    city_code: row.get(5)?,
                    keyword: row.get(6)?,
                    cohort_hint: row.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut list = Vec::new();
        for r in rows {
            list.push(r.map_err(|e| e.to_string())?);
        }
        Ok(list)
    }

    /// 将指定岗位标记为已投递
    pub fn mark_delivered(&self, platform: &str, url: &str) -> Result<(), String> {
        let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let key = dedup_key(url);
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE jobs SET status = 'delivered', delivered_at = ?1, fail_count = 0 WHERE platform = ?2 AND job_key = ?3",
            params![now, platform, key],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn rules(&self) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut q = conn.prepare("SELECT word FROM company_rules ORDER BY rowid").map_err(|e| e.to_string())?;
        q.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())
    }

    pub fn set_rules(&self, words: &[String]) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM company_rules", []).map_err(|e| e.to_string())?;
        for word in words.iter().map(|w| w.trim()).filter(|w| !w.is_empty()) {
            tx.execute("INSERT OR IGNORE INTO company_rules(word) VALUES (?)", [word])
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn change_bucket(&self, platform: &str, ids: &[i64], action: &str) -> Result<usize, String> {
        let condition = match action {
            "hold" => "bucket = 'pending'",
            "restore" => "bucket IN ('held','closed','review','contacted','cohort')",
            "remove" => "bucket IN ('pending','held','closed','review','contacted','cohort')",
            _ => return Err("未知操作".into()),
        };
        let op = match action {
            "hold" => "UPDATE jobs SET status='held'",
            "restore" => "UPDATE jobs SET status='pending',fail_count=0",
            _ => "DELETE FROM jobs",
        };
        self.conn.lock().map_err(|e| e.to_string())?.execute(
            &format!("{op} WHERE id IN (SELECT id FROM queue WHERE platform=?1 AND {condition}
                       AND id IN (SELECT value FROM json_each(?2)))"),
            params![platform, serde_json::json!(ids).to_string()]).map_err(|e| e.to_string())
    }

    pub fn set_aside(&self, platform: &str, url: &str, status: &str) -> Result<(), String> {
        self.conn.lock().map_err(|e| e.to_string())?.execute(
            "UPDATE jobs SET status=?1 WHERE platform=?2 AND job_key=?3 AND status='pending'",
            params![status, platform, dedup_key(url)]).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn count_stats(&self, platform: &str) -> (usize, usize, usize) {
        let Ok(conn) = self.conn.lock() else {
            return (0, 0, 0);
        };
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM queue WHERE platform = ?1 AND bucket = 'pending'",
                params![platform],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let delivered: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM jobs WHERE platform = ?1 AND status = 'delivered'",
                params![platform],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let today_prefix = format!("{}%", Local::now().format("%Y-%m-%d"));
        let delivered_today: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM jobs WHERE platform = ?1 AND status = 'delivered' AND delivered_at LIKE ?2",
                params![platform, today_prefix],
                |r| r.get(0),
            )
            .unwrap_or(0);
        (
            pending.max(0) as usize,
            delivered.max(0) as usize,
            delivered_today.max(0) as usize,
        )
    }

    pub fn list_pending_rows(&self, platform: &str) -> Result<Vec<JobRow>, String> {
        self.list_job_rows(platform, false)
    }

    /// 历史仅用于展示，选取投递和批量编辑仍按原始 bucket 限制。
    pub fn list_job_rows(&self, platform: &str, include_history: bool) -> Result<Vec<JobRow>, String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, url, title, company, salary, city_code, keyword, collected_at, fail_count, bucket, area, cohort_hint, delivered_at
                 FROM queue
                 WHERE platform = ?1 AND (?2 OR status != 'delivered')
                 ORDER BY city_code ASC, keyword ASC, id ASC",
            )
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![platform, include_history], |row| {
                let raw_salary: String = row.get(4)?;
                Ok(JobRow {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    company: row.get(3)?,
                    salary: decode_boss_salary(&raw_salary),
                    city_code: row.get(5)?,
                    keyword: row.get(6)?,
                    collected_at: row.get(7)?,
                    fail_count: row.get(8)?,
                    bucket: row.get(9)?,
                    area: row.get(10)?,
                    cohort_hint: row.get(11)?,
                    delivered_at: row.get(12)?,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut list = Vec::new();
        for r in rows {
            list.push(r.map_err(|e| e.to_string())?);
        }
        Ok(list)
    }

    /// 清除当前平台的已投递历史及去重记录
    pub fn clear_delivered(&self, platform: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "DELETE FROM jobs WHERE platform = ?1 AND status = 'delivered'",
            params![platform],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn load_config(&self) -> DeliverConfig {
        let Ok(conn) = self.conn.lock() else {
            return DeliverConfig::default();
        };
        let raw: Result<String, _> = conn.query_row(
            "SELECT value FROM kv_store WHERE key = 'config'",
            [],
            |r| r.get(0),
        );
        raw.ok()
            .and_then(|s| serde_json::from_str::<DeliverConfig>(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_config(&self, cfg: &DeliverConfig) -> Result<(), String> {
        let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
        let conn = self.conn.lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO kv_store (key, value) VALUES ('config', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_sqlite_dedup_and_multi_platform() {
        let tmp = PathBuf::from(std::env::temp_dir()).join("boss_deliver_test_dedup.db");
        let _ = std::fs::remove_file(&tmp);
        let db = JobDb::open(&tmp).unwrap();

        let item = JobItem {
            url: "https://www.zhipin.com/job_detail/abc.html?lid=123".to_string(),
            title: "Agent开发".to_string(),
            cohort_hint: String::new(),
            company: "测试公司".to_string(),
            salary: "\u{e032}\u{e036}-\u{e034}\u{e031}K".to_string(),
            area: "上海".to_string(),
            city_code: "101020100".to_string(),
            keyword: "agent开发".to_string(),
        };

        // 首次采集插入 1 条
        assert_eq!(db.insert_collected_jobs(PLATFORM_BOSS, &[item.clone()]).unwrap(), 1);
        // 相同 URL（不同 query 参数）自动去重，新增 0 条
        let mut dup = item.clone();
        dup.url = "https://www.zhipin.com/job_detail/abc.html?lid=999".to_string();
        assert_eq!(db.insert_collected_jobs(PLATFORM_BOSS, &[dup.clone()]).unwrap(), 0);

        // 薪资乱码自动解码
        let pending = db.selected_jobs(PLATFORM_BOSS, &[1]).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].salary, "15-30K");

        // 同一岗位跨分组命中，更新届别信息但保留首次分组和暂缓状态。
        db.change_bucket(PLATFORM_BOSS, &[1], "hold").unwrap();
        let repeated=JobItem{keyword:"新关键词".into(),city_code:"100010000".into(),
            cohort_hint:"27届".into(), ..dup.clone()};
        assert_eq!(db.insert_collected_jobs(PLATFORM_BOSS,&[repeated]).unwrap(),0);
        let held=db.list_job_rows(PLATFORM_BOSS,true).unwrap();
        assert_eq!(held.len(),1);
        assert_eq!(held[0].bucket,"held");
        assert_eq!(held[0].city_code,item.city_code);
        assert_eq!(held[0].keyword,item.keyword);
        assert_eq!(held[0].cohort_hint,"27届");
        db.change_bucket(PLATFORM_BOSS, &[1], "restore").unwrap();

        // 标记已投递后，再次采集同岗位依然被去重
        db.mark_delivered(PLATFORM_BOSS, &item.url).unwrap();
        assert_eq!(db.count_stats(PLATFORM_BOSS), (0, 1, 1));
        assert_eq!(db.insert_collected_jobs(PLATFORM_BOSS, &[item.clone()]).unwrap(), 0);

        // 历史在请求时可见，但不能通过队列操作再次投递、恢复或单独删除。
        assert!(db.list_pending_rows(PLATFORM_BOSS).unwrap().is_empty());
        let history = db.list_job_rows(PLATFORM_BOSS, true).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].bucket, "delivered");
        assert!(history[0].delivered_at.is_some());
        let sent_id = history[0].id;
        for action in ["hold", "restore", "remove"] {
            assert_eq!(db.change_bucket(PLATFORM_BOSS, &[sent_id], action).unwrap(), 0);
        }
        assert!(db.selected_jobs(PLATFORM_BOSS, &[sent_id]).unwrap().is_empty());
        assert_eq!(db.count_stats(PLATFORM_BOSS), (0, 1, 1));

        // 其他招聘平台独立命名空间不冲突
        assert_eq!(db.insert_collected_jobs("zhilian", &[item]).unwrap(), 1);
        assert_eq!(db.count_stats("zhilian"), (1, 0, 0));

        // 按城市与关键词删除待投岗位测试
        assert_eq!(db.change_bucket("zhilian", &[db.list_pending_rows("zhilian").unwrap()[0].id], "remove").unwrap(), 1);
        assert_eq!(db.count_stats("zhilian"), (0, 0, 0));

        db.set_rules(&["测试".into()]).unwrap();
        db.insert_collected_jobs("liepin", &[dup.clone()]).unwrap();
        let id = db.list_pending_rows("liepin").unwrap()[0].id;
        assert!(db.selected_jobs("liepin", &[id]).unwrap().is_empty());
        db.set_rules(&[]).unwrap();
        assert_eq!(db.selected_jobs("liepin", &[id]).unwrap().len(), 1);
        assert!(db.selected_jobs("boss", &[id]).unwrap().is_empty());
        assert!(db.selected_jobs("liepin", &[]).unwrap().is_empty());
        db.change_bucket("liepin", &[id], "hold").unwrap();
        assert_eq!(db.count_stats("liepin").0, 0);
        for bucket in ["closed", "review", "contacted"] {
            db.change_bucket("liepin", &[id], "restore").unwrap();
            db.set_aside("liepin", &dup.url, bucket).unwrap();
            assert_eq!(db.count_stats("liepin"), (0,0,0));
            assert_eq!(db.list_pending_rows("liepin").unwrap()[0].bucket, bucket);
        }
        drop(db);
        let _ = std::fs::remove_file(&tmp);
    }
}
