//! `Sample` の JSON キー名と型配列の定義 (T49.20)。

/// `/history` の 1 標本の列名 (この順で [`super::Sample::push_row`] が値を並べる)。
/// **キーを標本ごとに繰り返さない**ため、JSON は配列の配列にしてある (T12.4)。
pub const KEYS: [&str; 59] = [
    "t",
    "requests",
    "bytes",
    "active",
    "active_max",
    "hits",
    "misses",
    "stores",
    "evictions",
    "mem_used",
    "mem_limit",
    "disk_used",
    "disk_limit",
    "rss",
    "connects",
    "connect_ms_sum",
    "connect_ms_max",
    "connect_buckets",
    "forwards",
    "forward_ms_sum",
    "forward_ms_max",
    "forward_buckets",
    "errors",
    "errors_by_cause",
    "dns_misses",
    "dns_ms_sum",
    "threads",
    "threads_max",
    "fds",
    "fds_max",
    "max_fds",
    "evicted_idle",
    "waits",
    "wait_ms_sum",
    "wait_ms_max",
    "wait_buckets",
    "dns_warm",
    "requests_delta",
    "bytes_delta",
    "active_peak",
    // T16.0 で末尾に足したもの
    "dns_warm_max",
    "dns_warm_sum",
    "gauge_n",
    // T28.45 で末尾に足したもの (`connect` と同じ 4 列の形 + 1 列)
    "excesses",
    "excess_ms_sum",
    "excess_ms_max",
    "excess_buckets",
    "dns_fail_misses",
    // T29.12 で末尾に足したもの (名前解決を除いた「確立 − RTT」。`connect` と同じ 4 列の形)
    "conn_excesses",
    "conn_excess_ms_sum",
    "conn_excess_ms_max",
    "conn_excess_buckets",
    // T30.3 で末尾に足したもの (443・80 以外の宛先への試みと、そのエラー。`/slo` の `error_rate` が引く)
    "other_port_attempts",
    "other_port_errors",
    // T32.16 で末尾に足したもの (名前解決に失敗した試みが払った ms。`dns_slow` が引く)
    "dns_fail_ms_sum",
    // T33.3 で末尾に足したもの (443・80 宛ての、名前解決に成功したミスの回数と ms。`dns_slow` が読む)
    "web_dns_misses",
    "web_dns_ms_sum",
    // T41.1 で末尾に足したもの (前に一度でもつながった相手への 443・80 宛てのエラー。判定表 `T41` が読む)
    "known_peer_web_errors",
    // T44.8 で末尾に足したもの (443・80 宛ての成功した DNS ミスのうち 100 ms 以上の回数。`dns_slow` が読む)
    "web_dns_slow_misses",
];

/// [`KEYS`] と**同じ長さ・同じ並び**の「その列の読み方」(`/history` の `key_kinds`。T15.0)。
///
/// 累計と区間が同じ表に混ざっている (T12.4 で意図してそうした) ので、読む側が
/// 取り違える — T14.99 では分析役が 2 か所で間違えた。**列の名前からは読み方が分からない**
/// (`requests` は通算、`connects` は区間) ので、綴りを変えずに読み方を隣に出す:
///
/// - `time` … 窓の先頭の時刻 (epoch 秒)
/// - `cumulative` … **起動からの通算**。レートが欲しければ隣の標本との差を取る
///   (粗い解像度へは窓の最後の値で畳む。再起動をまたぐと段差が 1 つ出る)
/// - `delta` … **その区間に起きたぶん**だけ (粗い解像度へは足し合わせ)
/// - `gauge` … その瞬間の値 (粗い解像度へは平均。山は消える)。
///   **上限の列 (`max_fds`) だけは窓の最後の値**で畳む ([`super::Sample::downsample_iter`]。
///   `RLIMIT_NOFILE` はほぼ定数で、平均にすると上限が変わった瞬間だけ中途半端な数になる)
/// - `peak` … その区間の最大 (粗い解像度へも最大)
/// - `buckets` … **入れ子の配列**。要素ごとに足して畳む
///   (区間は `bounds_ms`、`errors_by_cause` は `causes` が名前を持つ)
pub const KEY_KINDS: [&str; KEYS.len()] = [
    "time",       // t
    "cumulative", // requests
    "cumulative", // bytes
    "gauge",      // active
    "peak",       // active_max
    "cumulative", // hits
    "cumulative", // misses
    "cumulative", // stores
    "cumulative", // evictions
    "gauge",      // mem_used
    "gauge",      // mem_limit
    "gauge",      // disk_used
    "gauge",      // disk_limit
    "gauge",      // rss
    "delta",      // connects
    "delta",      // connect_ms_sum
    "peak",       // connect_ms_max
    "buckets",    // connect_buckets
    "delta",      // forwards
    "delta",      // forward_ms_sum
    "peak",       // forward_ms_max
    "buckets",    // forward_buckets
    "delta",      // errors
    "buckets",    // errors_by_cause
    "delta",      // dns_misses
    "delta",      // dns_ms_sum
    "gauge",      // threads
    "peak",       // threads_max
    "gauge",      // fds
    "peak",       // fds_max
    "gauge",      // max_fds
    "cumulative", // evicted_idle
    "delta",      // waits
    "delta",      // wait_ms_sum
    "peak",       // wait_ms_max
    "buckets",    // wait_buckets
    "gauge",      // dns_warm
    "delta",      // requests_delta
    "delta",      // bytes_delta
    "peak",       // active_peak
    "peak",       // dns_warm_max
    "delta",      // dns_warm_sum
    "delta",      // gauge_n
    "delta",      // excesses
    "delta",      // excess_ms_sum
    "peak",       // excess_ms_max
    "buckets",    // excess_buckets
    "delta",      // dns_fail_misses
    "delta",      // conn_excesses
    "delta",      // conn_excess_ms_sum
    "peak",       // conn_excess_ms_max
    "buckets",    // conn_excess_buckets
    "delta",      // other_port_attempts
    "delta",      // other_port_errors
    "delta",      // dns_fail_ms_sum
    "delta",      // web_dns_misses
    "delta",      // web_dns_ms_sum
    "delta",      // known_peer_web_errors
    "delta",      // web_dns_slow_misses
];
