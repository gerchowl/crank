-- ADR-0009 §2.2.3, §2.5 (#719): the post-ride analysis's derived tables and the derived baselines.
--
-- Every table here is derived: rebuildable from `ride` + `ride_chunk` by the analysis executor, and removable
-- without losing anything the record holds (§2.5). This migration only creates tables; it reads no existing row, so
-- no old row can abort it (#739). Old rides are analysed after it by the executor's backfill (§2.2.1), where a
-- record that cannot be read fails that ride alone (`status = 'failed'`, §2.2.7), never the migration.
--
-- One row per analysed ride: what Review reads. `metrics_json` is the whole `RideAnalysis` in a `{"v":1,…}`
-- envelope exactly for an `ok` row; a `failed` row has the error instead (§2.2.7).
CREATE TABLE ride_analysis (
    ride_id TEXT PRIMARY KEY REFERENCES ride(id),
    version INTEGER NOT NULL CHECK (version >= 1),
    status TEXT NOT NULL CHECK (status IN ('ok', 'failed')),
    error TEXT,
    computed_at INTEGER NOT NULL,
    metrics_json TEXT CHECK (metrics_json IS NULL OR json_valid(metrics_json)),
    CHECK (CASE status
        WHEN 'ok' THEN metrics_json IS NOT NULL AND error IS NULL
        ELSE metrics_json IS NULL AND error IS NOT NULL
    END)
);
-- The backfill's "no row, or an older version" query.
CREATE INDEX ride_analysis_by_version ON ride_analysis(version);
-- The narrow tables are projections of `metrics_json`, written with it in one transaction (§2.2.3). Only valid
-- values have rows: a metric that is `invalid` for a ride has none, so SUM/AVG over a set never reads a 0 or a guess.
CREATE TABLE ride_metric (
    ride_id TEXT NOT NULL REFERENCES ride(id),
    metric TEXT NOT NULL,
    value REAL NOT NULL,
    PRIMARY KEY (ride_id, metric)
);
CREATE INDEX ride_metric_by_metric ON ride_metric(metric, ride_id);
-- Both MMP curves of the analysis (amended, #719): `all` is the best window per duration over every riding second,
-- flagged `self_paced` by the rule of §2.3.2; `self_paced` is the best over self-paced seconds only, every point of
-- it self-paced, which the CP fit reads (an ERG window that beats a self-paced effort must not hide it, #718).
CREATE TABLE ride_mmp (
    ride_id TEXT NOT NULL REFERENCES ride(id),
    curve TEXT NOT NULL CHECK (curve IN ('all', 'self_paced')),
    duration_s INTEGER NOT NULL CHECK (duration_s > 0),
    watts REAL NOT NULL,
    start_s INTEGER NOT NULL CHECK (start_s >= 0),
    self_paced INTEGER NOT NULL CHECK (self_paced IN (0, 1)),
    CHECK (curve = 'all' OR self_paced = 1),
    PRIMARY KEY (ride_id, curve, duration_s)
);
CREATE INDEX ride_mmp_by_duration ON ride_mmp(duration_s, curve);
-- Zone names as the tables write them: `Z1`…`Z7` (Coggan, at the ride's FTP), Friel's `Z1`…`Z4`, `Z5a`…`Z5c`
-- (% LTHR), five zones `Z1`…`Z5` (% HR max). A ride has one HR scheme, the one its snapshot's reference gives.
CREATE TABLE ride_zone_time (
    ride_id TEXT NOT NULL REFERENCES ride(id),
    scheme TEXT NOT NULL CHECK (scheme IN ('power_coggan7', 'hr_friel7', 'hr_max5')),
    zone TEXT NOT NULL,
    seconds INTEGER NOT NULL CHECK (seconds >= 0),
    PRIMARY KEY (ride_id, scheme, zone)
);
-- Fixed bins (power 10 W, HR 5 bpm, cadence 5 rpm), so distributions add up over a set; non-empty bins only.
CREATE TABLE ride_hist (
    ride_id TEXT NOT NULL REFERENCES ride(id),
    metric TEXT NOT NULL CHECK (metric IN ('power', 'hr', 'cadence')),
    bin_lo REAL NOT NULL,
    seconds INTEGER NOT NULL CHECK (seconds > 0),
    PRIMARY KEY (ride_id, metric, bin_lo)
);
-- Derived baselines (§2.2.5): recomputed after analyses, never written to `athlete_estimate`. `value_json` is a
-- `{"v":1,…}` envelope; `version` the analysis version it was computed at.
CREATE TABLE athlete_baseline (
    kind TEXT NOT NULL CHECK (kind IN ('hr_at_power', 'usual_tau', 'typical_distribution')),
    key TEXT NOT NULL,
    value_json TEXT NOT NULL CHECK (json_valid(value_json)),
    version INTEGER NOT NULL,
    computed_at INTEGER NOT NULL,
    PRIMARY KEY (kind, key)
);
