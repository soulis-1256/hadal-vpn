pub mod doh;
pub mod probe;
pub mod selection;
pub mod tournament;
pub mod traits;
pub mod types;

pub use doh::{
    discover_doh_ipv4s, discover_doh_ipv4s_with, discover_doh_ipv4s_with_http,
    discover_doh_pool_ipv4s_with, discover_doh_pool_ipv4s_with_http, parse_doh_ipv4_response,
    pooled_doh_urls, resolve_fastest_endpoint_ip, resolve_fastest_endpoint_ip_with,
    standard_doh_urls, ReqwestDohTransport, MAX_PROBED_IPS_PER_CLUSTER,
};
pub use probe::{
    df_ping_on_iface, discover_tunnel_pmtu_on_iface, discover_tunnel_pmtu_with, discover_wan_pmtu,
    discover_wan_pmtu_with_mark, discover_wan_pmtu_with_prober, measure_icmp_stats,
    measure_icmp_stats_on_iface, measure_icmp_stats_on_iface_with_mark,
    measure_icmp_stats_with_mark, parse_ping_output, pick_fastest_ipv4_with_mark,
    pick_fastest_ipv4_with_prober, probe_gaming_candidates, probe_gaming_candidates_with,
    probe_gaming_candidates_with_coords, resolve_game_cidrs, resolve_game_cidrs_with_prober,
    SystemNetworkProber, CANDIDATE_CLUSTER_LIMIT,
};
pub use selection::{
    finalize_gaming_candidates, infer_user_coords, pick_diverse_verify_targets,
    pick_pass2_finalists, select_candidate_clusters, sort_gaming_candidates,
};
pub use tournament::{
    apply_verified_results, build_verify_targets, detect_and_scan_gaming_with_daemon,
    detect_and_scan_gaming_with_daemon_control, detect_and_scan_gaming_with_deps,
    detect_and_scan_gaming_with_deps_control, lookup_ip_geo_coords, prepare_connect_target,
    prepare_connect_target_with, scan_gaming_with_daemon, scan_gaming_with_daemon_control,
    scan_gaming_with_deps, scan_gaming_with_deps_and_coords, scan_gaming_with_deps_control,
    verify_top_candidates_with, verify_top_candidates_with_control, ScanControl,
    ScanProgressCallback,
};
pub use traits::{DohTransport, NetworkProber};
pub use types::{
    build_endpoint_candidate, builtin_games, cidrs_from_ipv4s, estimate_fiber_rtt_ms,
    find_game_profile, find_game_region, find_nearest_game_region, haversine_km,
    is_special_cluster, is_virtual_cluster, recommended_wg_mtu, resolve_auto_game_region,
    resolve_gaming_target, strip_host_port, DetectedGameServer, EndpointCandidate, GameProfile,
    GameRegion, GamingScanProgress, GamingScanReport, PingStats,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::servers::{Cluster, Coordinates};

    #[test]
    fn parses_linux_ping_output() {
        let sample = "\
PING ping-de.ds.on.epicgames.com (3.66.90.29) 56(84) bytes of data.
64 bytes from ec2-3-66-90-29.eu-central-1.compute.amazonaws.com (3.66.90.29): icmp_seq=1 ttl=56 time=39.2 ms

--- ping-de.ds.on.epicgames.com ping statistics ---
5 packets transmitted, 5 received, 0% packet loss, time 804ms
rtt min/avg/max/mdev = 38.895/39.552/40.119/0.400 ms
";
        let stats = parse_ping_output("ping-de.ds.on.epicgames.com", sample).unwrap();
        assert!((stats.min_ms - 38.895).abs() < 0.001);
        assert!((stats.avg_ms - 39.552).abs() < 0.001);
        assert!((stats.mdev_ms - 0.400).abs() < 0.001);
        assert!((stats.loss_pct - 0.0).abs() < 0.001);
    }

    #[test]
    fn mtu_math_fits_pppoe_and_ethernet() {
        assert_eq!(recommended_wg_mtu(1492), 1412);
        assert_eq!(recommended_wg_mtu(1500), 1420);
        assert_eq!(recommended_wg_mtu(1300), 1280);
    }

    #[test]
    fn builtin_games_registry_has_verified_regions() {
        let games = builtin_games();
        assert!(games.len() >= 6);
        assert_eq!(
            find_game_region("fortnite", "eu-de").unwrap().ping_host,
            "ping-de.ds.on.epicgames.com"
        );
        assert_eq!(
            find_game_region("fortnite", "eu-de-gcp").unwrap().ping_host,
            "storage.europe-west3.rep.googleapis.com"
        );
        assert_eq!(
            find_game_region("fortnite", "eu-fr-gcp").unwrap().ping_host,
            "storage.europe-west9.rep.googleapis.com"
        );
        assert_eq!(
            find_game_region("fortnite", "eu-gb-gcp").unwrap().ping_host,
            "storage.europe-west2.rep.googleapis.com"
        );
        assert_eq!(
            find_game_region("fortnite", "eu-be-gcp").unwrap().ping_host,
            "storage.europe-west1.rep.googleapis.com"
        );
        assert_eq!(
            find_game_region("fortnite", "eu-it-gcp").unwrap().ping_host,
            "storage.europe-west8.rep.googleapis.com"
        );
        assert_eq!(
            find_game_region("apex", "eu-central-1").unwrap().ping_host,
            "dynamodb.eu-central-1.amazonaws.com"
        );
        assert_eq!(
            find_game_region("ffxiv", "eu-chaos").unwrap().ping_host,
            "neolobby06.ffxiv.com"
        );
        assert_eq!(
            find_game_region("wot", "eu1").unwrap().ping_host,
            "login.p1.worldoftanks.eu"
        );
        for g in &games {
            assert!(!g.regions.is_empty(), "game {} has no regions", g.id);
            for r in &g.regions {
                assert!(!r.ping_host.is_empty());
                assert!(find_game_region(&g.id, &r.id).is_some());
            }
        }
    }

    #[test]
    fn excludes_virtual_clusters_and_uses_realistic_fiber_rtt() {
        let vaduz = Cluster {
            id: "li-qvu".into(),
            country: Some("Liechtenstein".into()),
            country_code: Some("LI".into()),
            region: None,
            region_code: None,
            location: Some("Vaduz".into()),
            connection_name: Some("li-qvu.prod.surfshark.com".into()),
            pub_key: Some("pubkey-li".into()),
            load: Some(4),
            tags: vec!["virtual".into(), "p2p".into()],
            flag_url: None,
            cluster_type: Some("virtual".into()),
            coordinates: Some(Coordinates {
                latitude: Some(47.14),
                longitude: Some(9.52),
            }),
        };
        let vienna = Cluster {
            id: "at-vie".into(),
            country: Some("Austria".into()),
            country_code: Some("AT".into()),
            region: None,
            region_code: None,
            location: Some("Vienna".into()),
            connection_name: Some("at-vie.prod.surfshark.com".into()),
            pub_key: Some("pubkey-at".into()),
            load: Some(13),
            tags: vec!["p2p".into()],
            flag_url: None,
            cluster_type: None,
            coordinates: Some(Coordinates {
                latitude: Some(48.2085),
                longitude: Some(16.3721),
            }),
        };
        assert!(is_virtual_cluster(&vaduz));
        assert!(!is_virtual_cluster(&vienna));

        let target = find_game_region("fortnite", "eu-de").unwrap();
        let picked = select_candidate_clusters(
            &[vaduz, vienna],
            None,
            Some((target.latitude, target.longitude)),
            10,
        );
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].id, "at-vie");

        let est = estimate_fiber_rtt_ms(48.2085, 16.3721, target.latitude, target.longitude);
        assert!(
            est > 11.0 && est < 13.5,
            "unexpected Vienna->Frankfurt est {est}"
        );

        let mut cands = vec![
            EndpointCandidate {
                cluster_id: "at-vie".into(),
                domain: "at-vie.prod.surfshark.com".into(),
                endpoint_ip: "87.249.133.9".into(),
                location: "Vienna".into(),
                country: "Austria".into(),
                load: Some(12),
                direct_rtt_ms: 28.2,
                estimated_total_ms: 40.5,
                verified_tunnel_ms: Some(41.4),
                verified_mdev_ms: Some(0.2),
                verified_loss_pct: Some(0.0),
            },
            EndpointCandidate {
                cluster_id: "de-fra".into(),
                domain: "de-fra.prod.surfshark.com".into(),
                endpoint_ip: "138.199.19.159".into(),
                location: "Frankfurt".into(),
                country: "Germany".into(),
                load: Some(18),
                direct_rtt_ms: 39.0,
                estimated_total_ms: 39.8,
                verified_tunnel_ms: Some(39.9),
                verified_mdev_ms: Some(0.3),
                verified_loss_pct: Some(0.0),
            },
            EndpointCandidate {
                cluster_id: "it-mil".into(),
                domain: "it-mil.prod.surfshark.com".into(),
                endpoint_ip: "84.17.58.192".into(),
                location: "Milan".into(),
                country: "Italy".into(),
                load: Some(13),
                direct_rtt_ms: 30.2,
                estimated_total_ms: 40.9,
                verified_tunnel_ms: None,
                verified_mdev_ms: None,
                verified_loss_pct: None,
            },
        ];
        sort_gaming_candidates(&mut cands);
        assert_eq!(cands[0].cluster_id, "de-fra");
        assert_eq!(cands[1].cluster_id, "at-vie");
        assert_eq!(cands[2].cluster_id, "it-mil");
        assert_eq!(pick_diverse_verify_targets(&cands, 2).len(), 2);
    }

    fn make_cand(
        cluster: &str,
        ip: &str,
        est: f64,
        ver_avg: Option<f64>,
        ver_mdev: Option<f64>,
        loss: Option<f64>,
    ) -> EndpointCandidate {
        EndpointCandidate {
            cluster_id: cluster.into(),
            domain: format!("{cluster}.prod.surfshark.com"),
            endpoint_ip: ip.into(),
            location: cluster.into(),
            country: "Test".into(),
            load: Some(10),
            direct_rtt_ms: est - 1.0,
            estimated_total_ms: est,
            verified_tunnel_ms: ver_avg,
            verified_mdev_ms: ver_mdev,
            verified_loss_pct: loss,
        }
    }

    #[test]
    fn picks_distinct_slash16_providers_and_penalizes_loss_and_jitter() {
        let cands = vec![
            make_cand("de-fra", "138.199.19.160", 39.4, None, None, None),
            make_cand("de-fra", "138.199.19.162", 39.5, None, None, None),
            make_cand("de-fra", "138.199.19.164", 39.6, None, None, None),
            make_cand("de-fra", "156.146.33.77", 39.7, None, None, None),
            make_cand("at-vie", "87.249.133.9", 40.5, None, None, None),
            make_cand("at-vie", "89.187.168.39", 40.6, None, None, None),
        ];

        let picked = pick_diverse_verify_targets(&cands, 4);
        let picked_ips: Vec<&str> = picked.iter().map(|c| c.endpoint_ip.as_str()).collect();
        assert_eq!(
            picked_ips,
            vec![
                "138.199.19.160",
                "87.249.133.9",
                "156.146.33.77",
                "89.187.168.39"
            ]
        );

        let mut fin = cands.clone();
        finalize_gaming_candidates(&mut fin, 2, 10);
        let fra_ips: Vec<&str> = fin
            .iter()
            .filter(|c| c.cluster_id == "de-fra")
            .map(|c| c.endpoint_ip.as_str())
            .collect();
        assert_eq!(fra_ips, vec!["138.199.19.160", "156.146.33.77"]);

        let mut rank_test = vec![
            make_cand(
                "de-fra",
                "89.117.104.35",
                39.5,
                Some(39.8),
                Some(0.2),
                Some(25.0),
            ),
            make_cand(
                "de-fra",
                "138.199.19.162",
                39.5,
                Some(40.4),
                Some(2.0),
                Some(0.0),
            ),
            make_cand(
                "de-fra",
                "156.146.33.77",
                39.7,
                Some(40.6),
                Some(0.3),
                Some(0.0),
            ),
            make_cand("at-vie", "87.249.133.9", 38.0, None, None, None),
        ];
        sort_gaming_candidates(&mut rank_test);
        let order: Vec<&str> = rank_test.iter().map(|c| c.endpoint_ip.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "156.146.33.77",
                "138.199.19.162",
                "89.117.104.35",
                "87.249.133.9"
            ]
        );
    }

    #[test]
    fn pass1_covers_six_cities_and_pass2_probes_winning_siblings() {
        let cands = vec![
            make_cand("gr-ath", "79.127.181.166", 37.8, None, None, None),
            make_cand("gr-ath", "79.127.181.182", 38.0, None, None, None),
            make_cand("gr-ath", "149.102.246.196", 38.1, None, None, None),
            make_cand("at-vie", "87.249.133.9", 40.5, None, None, None),
            make_cand("at-vie", "37.19.195.83", 40.7, None, None, None),
            make_cand("de-fra", "89.117.104.12", 41.0, None, None, None),
            make_cand("bg-sof", "156.146.55.196", 43.8, None, None, None),
            make_cand("ch-zur", "169.150.197.12", 44.9, None, None, None),
            make_cand("cz-prg", "185.180.14.147", 45.1, None, None, None),
        ];

        // Pass 1 must cover all 6 distinct cities before doubling up on gr-ath
        let p1 = pick_diverse_verify_targets(&cands, 6);
        let p1_cities: Vec<&str> = p1.iter().map(|c| c.cluster_id.as_str()).collect();
        assert_eq!(
            p1_cities,
            vec!["gr-ath", "at-vie", "de-fra", "bg-sof", "ch-zur", "cz-prg"]
        );

        // Pass 2 probes top 3 verified winners + 1 fast unverified sibling from top 2 winning /16s
        let mut after_p1 = vec![
            make_cand("at-vie", "87.249.133.9", 40.5, Some(41.2), Some(0.4), Some(0.0)),
            make_cand("at-vie", "87.249.133.78", 40.8, None, None, None),
            make_cand("at-vie", "87.249.133.2", 48.0, None, None, None), // too slow (> +3ms)
            make_cand("de-fra", "89.117.104.25", 41.5, Some(42.0), Some(0.3), Some(0.0)),
            make_cand("de-fra", "89.117.104.12", 41.0, None, None, None),
            make_cand("cz-prg", "185.180.14.147", 42.1, Some(43.0), Some(0.5), Some(0.0)),
            make_cand("gr-ath", "79.127.181.166", 37.8, Some(46.0), Some(0.5), Some(0.0)),
            make_cand("gr-ath", "79.127.181.182", 38.0, None, None, None), // not a top-2 winner
        ];
        sort_gaming_candidates(&mut after_p1);
        let p2 = pick_pass2_finalists(&after_p1, 3, 2);
        let p2_ips: Vec<&str> = p2.iter().map(|c| c.endpoint_ip.as_str()).collect();
        assert_eq!(
            p2_ips,
            vec![
                "87.249.133.9",
                "89.117.104.25",
                "185.180.14.147",
                "87.249.133.78",
                "89.117.104.12",
            ]
        );
    }

    #[test]
    fn infers_user_coords_safely_from_unsecured_location() {
        use crate::servers::UserLocation;

        let make_geo_cluster = |id: &str, cc: &str, country: &str, city: &str, lat: f64, lon: f64| Cluster {
            id: id.into(),
            country: Some(country.into()),
            country_code: Some(cc.into()),
            region: None,
            region_code: None,
            location: Some(city.into()),
            connection_name: Some(format!("{id}.prod.surfshark.com")),
            pub_key: Some(format!("pk-{id}")),
            tags: Vec::new(),
            load: Some(20),
            coordinates: Some(Coordinates {
                latitude: Some(lat),
                longitude: Some(lon),
            }),
            flag_url: None,
            cluster_type: None,
        };

        let clusters = vec![
            make_geo_cluster("gr-ath", "GR", "Greece", "Athens", 37.98, 23.73),
            make_geo_cluster("us-nyc", "US", "United States", "New York", 40.71, -74.01),
            make_geo_cluster("us-sea", "US", "United States", "Seattle", 47.61, -122.33),
        ];

        // Secured location (active VPN exit) must never be treated as player's real coords
        let secured = UserLocation {
            ip: "185.180.14.147".into(),
            isp: None,
            country_code: Some("GR".into()),
            country: Some("Greece".into()),
            region: None,
            city: Some("Athens".into()),
            secured: true,
        };
        assert_eq!(infer_user_coords(&secured, &clusters), None);

        // Compact country suburb falls back to national centroid (Athens)
        let gr_suburb = UserLocation {
            ip: "5.55.10.204".into(),
            isp: None,
            country_code: Some("GR".into()),
            country: Some("Greece".into()),
            region: Some("Attica".into()),
            city: Some("Argyroúpoli".into()),
            secured: false,
        };
        assert_eq!(infer_user_coords(&gr_suburb, &clusters), Some((37.98, 23.73)));

        // Large country exact city match works
        let us_nyc = UserLocation {
            ip: "198.51.100.1".into(),
            isp: None,
            country_code: Some("US".into()),
            country: Some("United States".into()),
            region: Some("New York".into()),
            city: Some("New York".into()),
            secured: false,
        };
        assert_eq!(infer_user_coords(&us_nyc, &clusters), Some((40.71, -74.01)));

        // Large country suburb without city match safely returns None (no Kansas guess)
        let us_suburb = UserLocation {
            ip: "198.51.100.2".into(),
            isp: None,
            country_code: Some("US".into()),
            country: Some("United States".into()),
            region: Some("Washington".into()),
            city: Some("Bellevue".into()),
            secured: false,
        };
        assert_eq!(infer_user_coords(&us_suburb, &clusters), None);
    }

    #[test]
    fn matches_proton_game_processes_and_nearest_region_by_geo() {
        use crate::split_tunnel::{find_game_process_pids, ProcessSnapshot};

        let procs = vec![
            ProcessSnapshot {
                pid: 1001,
                ppid: Some(900),
                name: "FortniteClient-".into(), // 15-char truncated Linux comm
                exe: Some(std::path::PathBuf::from("/usr/bin/wine64-preloader")),
                cmd: vec![
                    r"C:\Program Files\Epic Games\Fortnite\FortniteGame\Binaries\Win64\FortniteClient-Win64-Shipping.exe".into(),
                ],
                is_thread: false,
            },
            ProcessSnapshot {
                pid: 1002,
                ppid: Some(1001),
                name: "EasyAntiCheat".into(),
                exe: None,
                cmd: vec!["EasyAntiCheat_EOS.exe".into()],
                is_thread: false,
            },
        ];
        let profile = find_game_profile("fortnite").unwrap();
        let pids = find_game_process_pids(&procs, &profile.process_aliases, 1);
        assert_eq!(pids, vec![1001, 1002]);

        let fra_gcp = find_nearest_game_region("fortnite", 50.11, 8.68, Some("Google LLC")).unwrap();
        assert_eq!(fra_gcp.id, "eu-de-gcp");

        let fra_aws = find_nearest_game_region("fortnite", 50.11, 8.68, Some("Amazon.com, Inc.")).unwrap();
        assert_eq!(fra_aws.id, "eu-de");
    }

    #[test]
    fn resolve_auto_game_region_adapts_globally_and_direct_beats_vpn_is_accurate() {
        // Explicit region IDs still resolve directly
        assert_eq!(
            resolve_auto_game_region("fortnite", "na-va", None)
                .unwrap()
                .id,
            "na-va"
        );
        // "auto" picks geographically nearest region anywhere in the world
        let tokyo = resolve_auto_game_region("fortnite", "auto", Some((35.68, 139.76))).unwrap();
        assert!(tokyo.id.starts_with("ap-tok"), "got {}", tokyo.id);
        let sydney =
            resolve_auto_game_region("fortnite", "auto", Some((-33.87, 151.21))).unwrap();
        assert!(sydney.id.starts_with("oce-syd"), "got {}", sydney.id);
        let us_west =
            resolve_auto_game_region("fortnite", "auto", Some((37.77, -122.42))).unwrap();
        assert!(us_west.id.starts_with("na-ncal"), "got {}", us_west.id);

        // Non-EU Fortnite GCP fallbacks & global AWS regions exist
        assert!(find_game_region("fortnite", "na-va-gcp").is_some());
        assert!(find_game_region("fortnite", "ap-tok-gcp").is_some());
        assert!(find_game_region("cs2", "eu-west-3").is_some());
        assert!(find_game_region("apex", "me-south-1").is_some());
        assert!(find_game_region("pubg", "af-south-1").is_some());

        // direct_beats_best_vpn returns true only when direct < best VPN
        let mut report = GamingScanReport {
            game_id: "fortnite".into(),
            region_id: "detected".into(),
            target_host: "198.51.100.1".into(),
            resolved_target_ip: Some("198.51.100.1".into()),
            baseline_direct: Some(PingStats {
                target: "198.51.100.1".into(),
                min_ms: 40.0,
                avg_ms: 41.2,
                max_ms: 42.0,
                mdev_ms: 0.4,
                loss_pct: 0.0,
            }),
            active_tunnel_ping: None,
            active_tunnel_label: None,
            wan_pmtu: 1500,
            recommended_mtu: 1420,
            candidates: vec![make_cand(
                "de-fra",
                "45.150.174.96",
                45.0,
                Some(46.8),
                Some(0.3),
                Some(0.0),
            )],
            game_cidrs: Vec::new(),
            detected_server: None,
            resolved_region_label: None,
        };
        assert!(report.direct_beats_best_vpn());
        assert_eq!(report.best_candidate_rtt_ms(), Some(46.8));

        report.candidates[0].verified_tunnel_ms = Some(39.8);
        assert!(!report.direct_beats_best_vpn());
        assert_eq!(report.best_candidate_rtt_ms(), Some(39.8));
    }
}
