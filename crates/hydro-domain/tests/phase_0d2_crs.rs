//! Phase 0D2 Domain Tests — CRS, Axis Order, Units, Ellipsoidal Local Tangent
//! Projection, 2D Similarity Control-Point Registration, and Cross-Source Merge Guards.

use hydro_domain::hydrograph::{
    AxisOrder, ControlPoint, CrsDefinition, HorizontalCrs, LengthUnit, ensure_crs_merge_compatible,
    fit_similarity_transform_2d, geographic_to_local_tangent_m,
    is_known_cgcs2000_gauss_kruger_epsg, source_to_engineering_m, validate_and_resolve_crs,
};

#[test]
fn length_unit_conversions_match_si_definitions() {
    assert!((LengthUnit::Millimeters.to_meters(1000.0) - 1.0).abs() < 1e-12);
    assert!((LengthUnit::Centimeters.to_meters(100.0) - 1.0).abs() < 1e-12);
    assert!((LengthUnit::Meters.to_meters(42.5) - 42.5).abs() < 1e-12);
    assert!((LengthUnit::Kilometers.to_meters(1.2) - 1200.0).abs() < 1e-12);
    assert!((LengthUnit::Inches.to_meters(10.0) - 0.254).abs() < 1e-12);
    assert!((LengthUnit::Feet.to_meters(100.0) - 30.48).abs() < 1e-9);
}

#[test]
fn crs_validation_blocks_unknown_unverified_epsg_and_negative_false_easting() {
    let unknown = CrsDefinition {
        horizontal: HorizontalCrs::Unknown,
        ..CrsDefinition::default()
    };
    assert!(validate_and_resolve_crs(&unknown).is_err());

    let unverified_geo = CrsDefinition {
        horizontal: HorizontalCrs::Geographic { epsg: 4269 },
        ..CrsDefinition::default()
    };
    assert!(validate_and_resolve_crs(&unverified_geo).is_err());

    let wgs84 = CrsDefinition {
        horizontal: HorizontalCrs::Geographic { epsg: 4326 },
        ..CrsDefinition::default()
    };
    assert!(validate_and_resolve_crs(&wgs84).is_ok());

    let cgcs_geo = CrsDefinition {
        horizontal: HorizontalCrs::Geographic { epsg: 4490 },
        ..CrsDefinition::default()
    };
    assert!(validate_and_resolve_crs(&cgcs_geo).is_ok());

    // Known CGCS2000 Gauss-Kruger EPSG passes without manual central meridian
    assert!(is_known_cgcs2000_gauss_kruger_epsg(4526));
    assert!(is_known_cgcs2000_gauss_kruger_epsg(4547));
    let known_proj = CrsDefinition {
        horizontal: HorizontalCrs::Projected {
            epsg: 4547,
            central_meridian_deg: None,
            false_easting_m: Some(500_000),
            zone_width_deg: Some(3),
        },
        ..CrsDefinition::default()
    };
    assert!(validate_and_resolve_crs(&known_proj).is_ok());

    // Unknown projected EPSG without central meridian is rejected
    let unverified_proj = CrsDefinition {
        horizontal: HorizontalCrs::Projected {
            epsg: 3857,
            central_meridian_deg: None,
            false_easting_m: None,
            zone_width_deg: None,
        },
        ..CrsDefinition::default()
    };
    assert!(validate_and_resolve_crs(&unverified_proj).is_err());

    // Negative false easting rejected
    let bad_fe = CrsDefinition {
        horizontal: HorizontalCrs::Projected {
            epsg: 4547,
            central_meridian_deg: Some(114),
            false_easting_m: Some(-100),
            zone_width_deg: Some(3),
        },
        ..CrsDefinition::default()
    };
    assert!(validate_and_resolve_crs(&bad_fe).is_err());
}

#[test]
fn axis_order_and_unit_scaling_are_applied_consistently() {
    let en_mm = CrsDefinition {
        horizontal: HorizontalCrs::LocalEngineering,
        axis_order: AxisOrder::EastNorth,
        horizontal_unit: LengthUnit::Millimeters,
        ..CrsDefinition::default()
    };
    let p_en = source_to_engineering_m(120_000.0, 45_000.0, &en_mm, None).unwrap();
    assert!((p_en.x - 120.0).abs() < 1e-9);
    assert!((p_en.y - 45.0).abs() < 1e-9);

    let ne_m = CrsDefinition {
        horizontal: HorizontalCrs::LocalEngineering,
        axis_order: AxisOrder::NorthEast,
        horizontal_unit: LengthUnit::Meters,
        ..CrsDefinition::default()
    };
    // Surveying convention: raw_x = North (3456.0), raw_y = East (1234.0)
    let p_ne = source_to_engineering_m(3456.0, 1234.0, &ne_m, None).unwrap();
    assert!((p_ne.x - 1234.0).abs() < 1e-9);
    assert!((p_ne.y - 3456.0).abs() < 1e-9);

    // Non-finite source coords must fail
    assert!(source_to_engineering_m(f64::NAN, 1.0, &en_mm, None).is_err());
    assert!(source_to_engineering_m(1.0, f64::INFINITY, &en_mm, None).is_err());
}

#[test]
fn geographic_local_tangent_projection_gives_true_ellipsoidal_meters() {
    // At latitude 39.9°N (Beijing), 0.001° lat ≈ 111.03 m, 0.001° lon ≈ 85.47 m
    // (Raw degree difference would be 0.001; Web Mercator would stretch by 1/cos(39.9°) ≈ 1.30x!)
    let origin = (116.400, 39.900);
    let north = geographic_to_local_tangent_m(116.400, 39.901, origin.0, origin.1);
    let east = geographic_to_local_tangent_m(116.401, 39.900, origin.0, origin.1);

    assert!((north.x).abs() < 1e-9);
    assert!((north.y - 111.03).abs() < 0.2, "got north.y = {}", north.y);
    assert!((east.y).abs() < 1e-9);
    assert!((east.x - 85.47).abs() < 0.2, "got east.x = {}", east.x);

    // Out-of-range lon/lat rejected
    let geo_crs = CrsDefinition {
        horizontal: HorizontalCrs::Geographic { epsg: 4326 },
        ..CrsDefinition::default()
    };
    assert!(source_to_engineering_m(200.0, 39.9, &geo_crs, Some(origin)).is_err());
    assert!(source_to_engineering_m(116.4, 95.0, &geo_crs, Some(origin)).is_err());
}

#[test]
fn similarity_transform_2d_handles_2_point_warning_3_point_validation_and_error_threshold() {
    // Ground-truth transform: scale = 0.001 (mm -> m), rotation = +90 deg, tx = 500, ty = 1000
    // a = 0, b = 0.001 => X = -0.001*y + 500, Y = 0.001*x + 1000
    let pts_2 = vec![
        ControlPoint {
            label: "CP1".into(),
            source_x: 0.0,
            source_y: 0.0,
            target_x_m: 500.0,
            target_y_m: 1000.0,
        },
        ControlPoint {
            label: "CP2".into(),
            source_x: 100_000.0,
            source_y: 0.0,
            target_x_m: 500.0,
            target_y_m: 1100.0,
        },
    ];
    let tf2 = fit_similarity_transform_2d(&pts_2).unwrap();
    assert!((tf2.scale - 0.001).abs() < 1e-9);
    assert!((tf2.rotation_deg - 90.0).abs() < 1e-6);
    assert!(
        !tf2.independent_check_valid,
        "2-point exact fit must NOT claim independent accuracy validation"
    );

    // 3+ points with tiny measurement noise (0.01 m) -> independent_check_valid == true
    let mut pts_3 = pts_2.clone();
    pts_3.push(ControlPoint {
        label: "CP3".into(),
        source_x: 0.0,
        source_y: 50_000.0,
        target_x_m: 450.01,
        target_y_m: 1000.0,
    });
    let tf3 = fit_similarity_transform_2d(&pts_3).unwrap();
    assert!(tf3.independent_check_valid);
    assert_eq!(tf3.residuals.len(), 3);
    assert!(tf3.rmse_m < 0.02);
    assert!(tf3.max_error_m < 0.02);

    // Excess residual exceeding max_allowed_rmse_m blocks CRS validation
    let mut pts_noisy = pts_2;
    pts_noisy.push(ControlPoint {
        label: "CP_BAD".into(),
        source_x: 0.0,
        source_y: 50_000.0,
        target_x_m: 455.0, // 5 m error!
        target_y_m: 1000.0,
    });
    let bad_crs = CrsDefinition {
        horizontal: HorizontalCrs::LocalEngineering,
        control_points: pts_noisy,
        max_allowed_rmse_m: Some(0.2),
        ..CrsDefinition::default()
    };
    assert!(validate_and_resolve_crs(&bad_crs).is_err());

    // Degenerate / single point / NaN rejected
    assert!(fit_similarity_transform_2d(&[]).is_err());
    assert!(
        fit_similarity_transform_2d(&[ControlPoint {
            label: "ONLY".into(),
            source_x: 0.0,
            source_y: 0.0,
            target_x_m: 0.0,
            target_y_m: 0.0,
        }])
        .is_err()
    );
    assert!(
        fit_similarity_transform_2d(&[
            ControlPoint {
                label: "A".into(),
                source_x: 10.0,
                source_y: 10.0,
                target_x_m: 10.0,
                target_y_m: 10.0,
            },
            ControlPoint {
                label: "B".into(),
                source_x: 10.0,
                source_y: 10.0,
                target_x_m: 20.0,
                target_y_m: 20.0,
            },
        ])
        .is_err()
    );
}

#[test]
fn cross_source_crs_merge_blocks_unknown_horizontal_mismatch_and_vertical_datum_mismatch() {
    let local_1985 = CrsDefinition {
        horizontal: HorizontalCrs::LocalEngineering,
        vertical_datum: Some("1985国家高程基准".into()),
        ..CrsDefinition::default()
    };
    let local_wusong = CrsDefinition {
        horizontal: HorizontalCrs::LocalEngineering,
        vertical_datum: Some("吴淞高程基准".into()),
        ..CrsDefinition::default()
    };
    let wgs84 = CrsDefinition {
        horizontal: HorizontalCrs::Geographic { epsg: 4326 },
        vertical_datum: Some("1985国家高程基准".into()),
        ..CrsDefinition::default()
    };
    let unknown = CrsDefinition {
        horizontal: HorizontalCrs::Unknown,
        ..CrsDefinition::default()
    };

    assert!(ensure_crs_merge_compatible(&local_1985, &local_1985).is_ok());
    assert!(
        ensure_crs_merge_compatible(&local_1985, &local_wusong).is_err(),
        "different vertical datums must block merge even when horizontal CRS matches"
    );
    assert!(
        ensure_crs_merge_compatible(&local_1985, &wgs84).is_err(),
        "different horizontal CRS without similarity transform must block merge"
    );
    assert!(ensure_crs_merge_compatible(&local_1985, &unknown).is_err());
}
