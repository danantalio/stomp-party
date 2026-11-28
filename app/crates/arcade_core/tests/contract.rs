use arcade_core::{
    rasterize_canvas, save_rgba_png, ArcadeHit, ArcadePresence, FloorRipplesGame, GameContext,
    MiniGame, SynthCue, TargetSmashGame,
};

#[test]
fn target_smash_pops_three_simultaneous_balls_and_updates_high_score() {
    let aspect = 16.0 / 9.0;
    let mut game = TargetSmashGame::new();
    let targets = [[0.20_f32, 0.40], [0.50, 0.50], [0.80, 0.60]];
    game.place_targets_at_norm(&targets, aspect);

    let hits: Vec<ArcadeHit> = targets
        .iter()
        .map(|&pos_norm| ArcadeHit {
            pos_norm,
            area_cm2: 165.0,
        })
        .collect();

    let ctx = GameContext {
        aspect_ratio: aspect,
        dt_secs: 1.0 / 60.0,
        high_scores: &[500, 300],
    };
    let out = game.update(&ctx, &hits, &[]);
    assert_eq!(
        game.total_pops(),
        3,
        "all 3 simultaneous targets should pop"
    );
    assert_eq!(game.hud_summary().combo, 3);
    assert!(game.hud_summary().score > 1000);
    assert!(out.audio_cues.len() >= 3);

    // Finish round and verify high-score emission + wall replay button.
    game.set_time_remaining(0.01);
    let end_out = game.update(&ctx, &[], &[]);
    assert!(end_out.new_high_score.is_some());
    assert!(end_out.audio_cues.contains(&SynthCue::RoundFanfare));
    assert!(game.hud_summary().is_round_over);

    // Advance past 2.0s grace delay and hit center-bottom replay target.
    for _ in 0..130 {
        let _ = game.update(&ctx, &[], &[]);
    }
    let replay_hit = [ArcadeHit {
        pos_norm: [0.5, 0.79],
        area_cm2: 150.0,
    }];
    let _ = game.update(&ctx, &replay_hit, &[]);
    assert!(!game.hud_summary().is_round_over);
    assert_eq!(game.hud_summary().score, 0);
}

#[test]
fn target_smash_round_expiry_reports_high_score_before_same_frame_hit() {
    let aspect = 16.0 / 9.0;
    let mut game = TargetSmashGame::new();
    game.place_targets_at_norm(&[[0.5, 0.5]], aspect);
    game.set_time_remaining(0.01);

    let ctx = GameContext {
        aspect_ratio: aspect,
        dt_secs: 1.0 / 60.0,
        high_scores: &[],
    };
    let hit = [ArcadeHit {
        pos_norm: [0.5, 0.5],
        area_cm2: 165.0,
    }];

    let out = game.update(&ctx, &hit, &[]);

    assert_eq!(out.new_high_score, Some(0));
    assert!(game.hud_summary().score > 0);
    assert!(game.hud_summary().is_round_over);
}

#[test]
fn floor_ripples_reacts_to_multiple_moving_players_and_rasterizes_png() {
    let aspect = 16.0 / 9.0;
    let mut game = FloorRipplesGame::new();
    let ctx = GameContext {
        aspect_ratio: aspect,
        dt_secs: 1.0 / 60.0,
        high_scores: &[],
    };
    let presences = [
        ArcadePresence {
            id: 1,
            pos_norm: [0.3, 0.4],
            velocity_norm_s: [0.6, 0.1],
            dwell_ms: 500,
        },
        ArcadePresence {
            id: 2,
            pos_norm: [0.7, 0.6],
            velocity_norm_s: [-0.4, 0.3],
            dwell_ms: 800,
        },
    ];
    let out = game.update(&ctx, &[], &presences);
    assert!(game.total_ripples_spawned() >= 2);
    assert!(out
        .audio_cues
        .iter()
        .any(|c| matches!(c, SynthCue::WaterPlink { .. })));

    let img = rasterize_canvas(&out.canvas, 320, 180);
    assert_eq!(img.data.len(), 320 * 180 * 4);
    let tmp = std::env::temp_dir().join("projector_arcade_floor_test.png");
    save_rgba_png(&tmp, &img).unwrap();
    assert!(std::fs::metadata(&tmp).unwrap().len() > 500);
    let _ = std::fs::remove_file(&tmp);
}
