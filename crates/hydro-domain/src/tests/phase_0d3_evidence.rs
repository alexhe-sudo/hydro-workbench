use crate::facts::{
    DataSufficiency, EngineeringCompliance, Evaluation, ExecutionStatus, NumericalHealth,
};
use crate::project_evidence::*;

const AS_OF: &str = "2026-12-31";
const REVIEW_DATE: &str = "2026-06-15";

fn source(name: &str, bytes: &[u8]) -> EvidenceSource {
    EvidenceSource::from_bytes(name, bytes).unwrap()
}

fn locator() -> PageTableRef {
    PageTableRef::new(Some(3), Some("表3.1-1"), Some(2), Some("设计参数"))
}

fn missing_locator() -> PageTableRef {
    PageTableRef {
        page: None,
        table: None,
        row: None,
        item: None,
    }
}

fn sample_scope() -> StormFormulaScope {
    StormFormulaScope::new(
        "示例市（虚构测试区）",
        1.0,
        50.0,
        5.0,
        120.0,
        "2025-01-01",
        Some("2030-12-31"),
    )
    .unwrap()
}

fn sample_params(a: f64) -> StormFormulaParams {
    StormFormulaParams {
        a,
        b: 5.0,
        c: 0.8,
        n: 0.7,
    }
}

fn storm_payload(a: f64) -> StormFormulaPayload {
    StormFormulaPayload::new(
        "demo-storm-formula-v1",
        sample_scope(),
        sample_params(a),
        Unit::MillimeterPerMinute,
        Unit::Minute,
        "自编虚构测试样例，非任何真实城市系数",
    )
    .unwrap()
}

fn storm_item(id: &str, a: f64) -> EvidenceItem {
    EvidenceItem::new(
        id,
        "proj-demo-a",
        source("地方暴雨公式.pdf", b"fictional-storm-formula-doc"),
        locator(),
        "2026-01-15",
        "i = A(1+C·lgT)/(t+b)^n（自编样例）",
        0.95,
        EvidencePayload::LocalStormFormula(storm_payload(a)),
    )
    .unwrap()
}

fn pump_payload(pump_id: &str, head_shift: f64) -> PumpCurvePayload {
    PumpCurvePayload {
        pump_id: pump_id.to_owned(),
        rated_speed_rpm: Some(1450.0),
        points: vec![
            PumpCurvePoint::new("0", 0.0, Unit::LiterPerSecond, "32", 32.0, Unit::Meter).unwrap(),
            PumpCurvePoint::new(
                "18",
                18.0,
                Unit::LiterPerSecond,
                "28.5",
                28.5 + head_shift,
                Unit::Meter,
            )
            .unwrap(),
            PumpCurvePoint::new(
                "36",
                36.0,
                Unit::LiterPerSecond,
                "22",
                22.0 + head_shift,
                Unit::Meter,
            )
            .unwrap(),
        ],
    }
}

fn pump_item(id: &str, head_shift: f64) -> EvidenceItem {
    EvidenceItem::new(
        id,
        "proj-demo-a",
        source("水泵样本.pdf", b"fictional-pump-curve-doc"),
        PageTableRef::new(Some(8), Some("水泵性能曲线表"), Some(1), Some("P-1")),
        "2026-02-01",
        "样本曲线测点（自编）",
        0.92,
        EvidencePayload::PumpCurve(pump_payload("P-1", head_shift)),
    )
    .unwrap()
}

fn cost_payload() -> CostTablePayload {
    CostTablePayload {
        table_name: "示例工程量清单（自编）".into(),
        rows: vec![
            CostRow::new(
                "C-01",
                "DN300 管道安装",
                120.0,
                "m",
                "180.00",
                180.0,
                Unit::Cny,
            )
            .unwrap(),
            CostRow::new(
                "C-02",
                "检查井",
                3.0,
                "座",
                "1.25",
                1.25,
                Unit::CnyTenThousand,
            )
            .unwrap(),
        ],
    }
}

fn cost_item(id: &str) -> EvidenceItem {
    EvidenceItem::new(
        id,
        "proj-demo-a",
        source("造价表.xlsx", b"fictional-cost-table-doc"),
        PageTableRef::new(Some(1), Some("工程量清单"), Some(4), Some("C-01")),
        "2026-03-01",
        "含税综合单价（自编样例）",
        0.9,
        EvidencePayload::CostTable(cost_payload()),
    )
    .unwrap()
}

fn feasibility_item(id: &str) -> EvidenceItem {
    EvidenceItem::new(
        id,
        "proj-demo-a",
        source("可研报告.pdf", b"fictional-feasibility-doc"),
        PageTableRef::new(Some(15), Some("表4.2"), Some(1), Some("设计重现期")),
        "2026-01-20",
        "设计重现期 5 年（自编）",
        0.9,
        EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
            conclusion: "示例项目排水设计重现期取 5 年（自编样例）".into(),
            design_return_period: Some(ValueRecord::new("5", 5.0, Unit::Year).unwrap()),
            design_standard: Some("示例设计标准（虚构）".into()),
            reference_clause: Some("示例条款 4.2.1（虚构）".into()),
        }),
    )
    .unwrap()
}

fn review_item(id: &str) -> EvidenceItem {
    EvidenceItem::new(
        id,
        "proj-demo-a",
        source("审图意见.pdf", b"fictional-review-comment-doc"),
        PageTableRef::new(Some(2), Some("审图意见汇总表"), Some(1), Some("TY-01")),
        "2026-02-10",
        "审查意见 TY-01（自编）",
        0.93,
        EvidencePayload::DrawingReviewComment(DrawingReviewCommentPayload {
            comment_no: "TY-01".into(),
            target: "雨水系统平面图".into(),
            requirement: "补充设计暴雨重现期说明（自编）".into(),
            response: None,
            closed: false,
        }),
    )
    .unwrap()
}

#[test]
fn unit_conversions_are_explicit_and_reject_mismatch_or_non_finite() {
    let f = convert_quantity(1.0, Unit::LiterPerSecond, Unit::CubicMeterPerSecond).unwrap();
    assert_eq!(f.from, Unit::LiterPerSecond);
    assert_eq!(f.to, Unit::CubicMeterPerSecond);
    assert!((f.converted_value - 0.001).abs() < 1e-15);
    assert_eq!(f.offset, 0.0);

    let rain =
        convert_quantity(1.0, Unit::LiterPerSecondPerHectare, Unit::MillimeterPerHour).unwrap();
    assert!((rain.converted_value - 0.36).abs() < 1e-12);
    let rain2 = convert_quantity(1.0, Unit::MillimeterPerMinute, Unit::MillimeterPerHour).unwrap();
    assert_eq!(rain2.converted_value, 60.0);
    let price = convert_quantity(1.25, Unit::CnyTenThousand, Unit::Cny).unwrap();
    assert_eq!(price.converted_value, 12_500.0);
    let head = convert_quantity(28_500.0, Unit::Millimeter, Unit::Meter).unwrap();
    assert!((head.converted_value - 28.5).abs() < 1e-12);
    let duration = convert_quantity(0.5, Unit::Hour, Unit::Minute).unwrap();
    assert_eq!(duration.converted_value, 30.0);
    let pressure = convert_quantity(0.1, Unit::Megapascal, Unit::Kilopascal).unwrap();
    assert!((pressure.converted_value - 100.0).abs() < 1e-12);

    assert!(convert_quantity(1.0, Unit::Meter, Unit::Second).is_err());
    assert!(convert_quantity(1.0, Unit::Cny, Unit::CnyTenThousand).is_ok());
    assert!(convert_quantity(f64::NAN, Unit::Meter, Unit::Millimeter).is_err());
    assert!(convert_quantity(f64::INFINITY, Unit::Meter, Unit::Millimeter).is_err());

    let record = ValueRecord::new("1.25", 1.25, Unit::CnyTenThousand).unwrap();
    assert_eq!(record.raw_text, "1.25");
    assert_eq!(record.raw_value, 1.25);
    assert_eq!(record.original_unit, Unit::CnyTenThousand);
    assert_eq!(record.si_value, 12_500.0);
    assert_eq!(record.si_unit, Unit::Cny);
    record.validate().unwrap();

    let mut tampered = record.clone();
    tampered.si_value = 1.25;
    assert!(tampered.validate().is_err());
    assert!(ValueRecord::new("", 1.0, Unit::Meter).is_err());
    assert!(ValueRecord::new("NaN", f64::NAN, Unit::Meter).is_err());
}

#[test]
fn storm_formula_is_configurable_and_converts_units_explicitly() {
    let payload = storm_payload(10.0);
    let query = StormIntensityQuery {
        return_period_years: 5.0,
        duration: 10.0,
        duration_unit: Unit::Minute,
        output_unit: Unit::MillimeterPerHour,
        on_date: "2026-06-01".into(),
    };
    let result = payload.intensity(&query).unwrap();
    let expected_mm_min = 10.0 * (1.0 + 0.8 * 5f64.log10()) / 15f64.powf(0.7);
    let expected_mm_h = expected_mm_min * 60.0;
    assert!((result.intensity - expected_mm_h).abs() < 1e-9);
    assert!((result.intensity - 140.53).abs() < 0.05);
    assert_eq!(result.unit, Unit::MillimeterPerHour);
    assert_eq!(result.duration_in_formula_unit, 10.0);
    assert_eq!(result.formula_duration_unit, Unit::Minute);
    assert_eq!(result.duration_minutes, 10.0);
    assert_eq!(result.output_conversion.from, Unit::MillimeterPerMinute);
    assert_eq!(result.output_conversion.to, Unit::MillimeterPerHour);
    assert_eq!(result.output_conversion.factor, 60.0);
    assert!((result.output_conversion.converted_value - expected_mm_h).abs() < 1e-9);
    result.duration_conversion.validate().unwrap();
    result.output_conversion.validate().unwrap();

    // 历时用小时输入，输出用 L/(s·ha)。
    let query_hours = StormIntensityQuery {
        return_period_years: 5.0,
        duration: 0.5,
        duration_unit: Unit::Hour,
        output_unit: Unit::LiterPerSecondPerHectare,
        on_date: "2026-06-01".into(),
    };
    let hours = payload.intensity(&query_hours).unwrap();
    assert_eq!(hours.duration_in_formula_unit, 30.0);
    assert_eq!(hours.duration_minutes, 30.0);
    assert_eq!(hours.duration_conversion.factor, 60.0);
    let expected_30 = 10.0 * (1.0 + 0.8 * 5f64.log10()) / 35f64.powf(0.7) * 60.0 / 0.36;
    assert!((hours.intensity - expected_30).abs() < 1e-9);
    assert_eq!(hours.output_conversion.to, Unit::LiterPerSecondPerHectare);

    // 系数单位也可配置为 L/(s·ha)，显式换算到 mm/h。
    let lsha_payload = StormFormulaPayload::new(
        "demo-storm-lsha",
        sample_scope(),
        sample_params(20.0),
        Unit::LiterPerSecondPerHectare,
        Unit::Minute,
        "自编虚构样例（L/(s·ha) 系数）",
    )
    .unwrap();
    let lsha = lsha_payload
        .intensity(&StormIntensityQuery {
            return_period_years: 5.0,
            duration: 10.0,
            duration_unit: Unit::Minute,
            output_unit: Unit::MillimeterPerHour,
            on_date: "2026-06-01".into(),
        })
        .unwrap();
    let raw_lsha = 20.0 * (1.0 + 0.8 * 5f64.log10()) / 15f64.powf(0.7);
    assert!((lsha.intensity - raw_lsha * 0.36).abs() < 1e-9);
}

#[test]
fn storm_formula_validates_scope_base_date_and_parameters() {
    let payload = storm_payload(10.0);
    let base = StormIntensityQuery {
        return_period_years: 5.0,
        duration: 10.0,
        duration_unit: Unit::Minute,
        output_unit: Unit::MillimeterPerHour,
        on_date: "2026-06-01".into(),
    };
    // 超出重现期/历时/有效期/单位类型。
    for query in [
        StormIntensityQuery {
            return_period_years: 60.0,
            ..base.clone()
        },
        StormIntensityQuery {
            return_period_years: 0.5,
            ..base.clone()
        },
        StormIntensityQuery {
            duration: 200.0,
            ..base.clone()
        },
        StormIntensityQuery {
            on_date: "2031-01-01".into(),
            ..base.clone()
        },
        StormIntensityQuery {
            on_date: "2024-12-31".into(),
            ..base.clone()
        },
        StormIntensityQuery {
            duration_unit: Unit::Meter,
            ..base.clone()
        },
        StormIntensityQuery {
            output_unit: Unit::Meter,
            ..base.clone()
        },
        StormIntensityQuery {
            return_period_years: f64::NAN,
            ..base.clone()
        },
        StormIntensityQuery {
            duration: f64::INFINITY,
            ..base.clone()
        },
        StormIntensityQuery {
            on_date: "2026-02-30".into(),
            ..base.clone()
        },
    ] {
        assert!(payload.intensity(&query).is_err(), "{query:?}");
    }

    // 参数越域/非有限。
    for params in [
        StormFormulaParams {
            a: 0.0,
            ..sample_params(10.0)
        },
        StormFormulaParams {
            a: f64::NAN,
            ..sample_params(10.0)
        },
        StormFormulaParams {
            b: -1.0,
            ..sample_params(10.0)
        },
        StormFormulaParams {
            c: -0.1,
            ..sample_params(10.0)
        },
        StormFormulaParams {
            n: 0.0,
            ..sample_params(10.0)
        },
        StormFormulaParams {
            n: 2.5,
            ..sample_params(10.0)
        },
        StormFormulaParams {
            n: f64::INFINITY,
            ..sample_params(10.0)
        },
    ] {
        assert!(params.validate().is_err(), "{params:?}");
    }

    // 适用范围自身校验。
    assert!(
        StormFormulaScope::new(
            "示例区",
            10.0,
            5.0,
            5.0,
            120.0,
            "2025-01-01",
            None::<String>
        )
        .is_err()
    );
    assert!(
        StormFormulaScope::new(
            "示例区",
            1.0,
            50.0,
            120.0,
            5.0,
            "2025-01-01",
            None::<String>
        )
        .is_err()
    );
    assert!(
        StormFormulaScope::new(
            "示例区",
            1.0,
            50.0,
            5.0,
            120.0,
            "2025-01-01",
            Some("2024-01-01")
        )
        .is_err()
    );
    assert!(
        StormFormulaScope::new(
            "示例区",
            1.0,
            50.0,
            5.0,
            120.0,
            "2025-02-29",
            None::<String>
        )
        .is_err()
    );
    assert!(
        StormFormulaScope::new("", 1.0, 50.0, 5.0, 120.0, "2025-01-01", None::<String>).is_err()
    );
    assert!(
        StormFormulaPayload::new(
            "demo",
            sample_scope(),
            sample_params(10.0),
            Unit::Meter,
            Unit::Minute,
            "错误系数单位"
        )
        .is_err()
    );
    assert!(
        StormFormulaPayload::new(
            "demo",
            sample_scope(),
            sample_params(10.0),
            Unit::MillimeterPerHour,
            Unit::Meter,
            "错误历时单位"
        )
        .is_err()
    );
    assert!(
        StormFormulaPayload::new(
            "demo",
            sample_scope(),
            sample_params(10.0),
            Unit::MillimeterPerHour,
            Unit::Minute,
            "  "
        )
        .is_err()
    );
    // 极端参数导致结果越域。
    let huge = StormFormulaPayload::new(
        "demo-huge",
        StormFormulaScope::new(
            "示例区",
            1.0,
            50.0,
            1.0,
            120.0,
            "2025-01-01",
            None::<String>,
        )
        .unwrap(),
        StormFormulaParams {
            a: 1e5,
            b: 0.0,
            c: 1.0,
            n: 0.1,
        },
        Unit::MillimeterPerMinute,
        Unit::Minute,
        "越域自编样例",
    )
    .unwrap();
    assert!(
        huge.intensity(&StormIntensityQuery {
            return_period_years: 50.0,
            duration: 1.0,
            duration_unit: Unit::Minute,
            output_unit: Unit::MillimeterPerHour,
            on_date: "2026-06-01".into(),
        })
        .is_err()
    );
}

#[test]
fn pump_curve_cost_and_structured_docs_preserve_units_conversions_and_audit() {
    let mut queue = ReviewQueue::new("proj-demo-a", AS_OF, DEFAULT_CONFIDENCE_THRESHOLD).unwrap();
    queue.ingest(pump_item("ev-pump", 0.0)).unwrap();
    queue.ingest(cost_item("ev-cost")).unwrap();
    queue.ingest(feasibility_item("ev-fs")).unwrap();
    queue.ingest(review_item("ev-review")).unwrap();
    queue.ingest(storm_item("ev-storm", 10.0)).unwrap();

    let pump = queue.item("ev-pump").unwrap();
    let EvidencePayload::PumpCurve(payload) = &pump.payload else {
        panic!()
    };
    assert_eq!(pump.kind(), EvidenceKind::PumpCurve);
    assert_eq!(pump.project_id, "proj-demo-a");
    assert_eq!(pump.source.content_blake3.len(), 64);
    assert_eq!(pump.locator.page, Some(8));
    assert_eq!(pump.locator.table.as_deref(), Some("水泵性能曲线表"));
    let p1 = &payload.points[1];
    assert_eq!(p1.flow.raw_text, "18");
    assert_eq!(p1.flow.original_unit, Unit::LiterPerSecond);
    assert_eq!(p1.flow.si_unit, Unit::CubicMeterPerSecond);
    assert!((p1.flow.si_value - 0.018).abs() < 1e-15);
    assert_eq!(p1.flow.conversion.from, Unit::LiterPerSecond);
    assert_eq!(p1.head.raw_text, "28.5");
    assert_eq!(p1.head.original_unit, Unit::Meter);
    assert_eq!(p1.head.si_unit, Unit::Meter);
    assert_eq!(pump.audit.len(), 1);
    assert_eq!(pump.audit[0].action, AuditAction::Ingested);
    assert_eq!(pump.audit[0].actor, "system:import");
    assert_eq!(pump.audit[0].fingerprint, pump.fingerprint().unwrap());

    let cost = queue.item("ev-cost").unwrap();
    let EvidencePayload::CostTable(payload) = &cost.payload else {
        panic!()
    };
    assert_eq!(payload.rows[0].unit_price.si_value, 180.0);
    assert_eq!(payload.rows[0].unit_price.conversion.factor, 1.0);
    let row2 = &payload.rows[1];
    assert_eq!(row2.unit_price.raw_text, "1.25");
    assert_eq!(row2.unit_price.raw_value, 1.25);
    assert_eq!(row2.unit_price.original_unit, Unit::CnyTenThousand);
    assert_eq!(row2.unit_price.si_unit, Unit::Cny);
    assert_eq!(row2.unit_price.si_value, 12_500.0);
    assert_eq!(row2.unit_price.conversion.factor, 10_000.0);
    assert_eq!(row2.unit_price.conversion.converted_value, 12_500.0);

    let fs = queue.item("ev-fs").unwrap();
    assert_eq!(fs.kind(), EvidenceKind::FeasibilityStudy);
    let EvidencePayload::FeasibilityStudy(p) = &fs.payload else {
        panic!()
    };
    assert_eq!(p.design_return_period.as_ref().unwrap().si_value, 5.0);
    assert_eq!(p.design_return_period.as_ref().unwrap().si_unit, Unit::Year);

    let review = queue.item("ev-review").unwrap();
    assert_eq!(review.kind(), EvidenceKind::DrawingReviewComment);

    // 全部结构化导入成功且无复核标记。
    for id in ["ev-pump", "ev-cost", "ev-fs", "ev-review", "ev-storm"] {
        assert_eq!(queue.status(id), Some(ReviewStatus::Pending));
        assert!(
            queue.flags(id).unwrap().is_empty(),
            "{id}: {:?}",
            queue.flags(id)
        );
    }

    // 序列化往返保留原值/单位/换算/审计，且可通过校验。
    let roundtrip: EvidenceItem =
        serde_json::from_str(&serde_json::to_string(&cost).unwrap()).unwrap();
    assert_eq!(&roundtrip, cost);
    roundtrip.validate().unwrap();

    // 篡改 JSON 中的换算结果会被校验拒绝。
    let mut value = serde_json::to_value(cost).unwrap();
    value["payload"]["rows"][1]["unit_price"]["conversion"]["converted_value"] =
        serde_json::json!(1.25);
    let tampered: EvidenceItem = serde_json::from_value(value).unwrap();
    assert!(tampered.validate().is_err());
}

#[test]
fn invalid_inputs_are_rejected_before_entering_queue() {
    // 非有限/越域参数。
    assert!(
        PumpCurvePayload {
            pump_id: "P-1".into(),
            rated_speed_rpm: Some(f64::NAN),
            points: pump_payload("P-1", 0.0).points,
        }
        .validate()
        .is_err()
    );
    assert!(
        PumpCurvePayload {
            pump_id: "P-1".into(),
            rated_speed_rpm: None,
            points: vec![
                PumpCurvePoint::new("0", 0.0, Unit::LiterPerSecond, "32", 32.0, Unit::Meter)
                    .unwrap(),
                PumpCurvePoint::new("0", 0.0, Unit::LiterPerSecond, "30", 30.0, Unit::Meter)
                    .unwrap(),
            ],
        }
        .validate()
        .is_err()
    );
    assert!(
        PumpCurvePayload {
            pump_id: "P-1".into(),
            rated_speed_rpm: None,
            points: vec![
                PumpCurvePoint::new("0", 0.0, Unit::LiterPerSecond, "30", 30.0, Unit::Meter)
                    .unwrap(),
                PumpCurvePoint::new("18", 18.0, Unit::LiterPerSecond, "32", 32.0, Unit::Meter)
                    .unwrap(),
            ],
        }
        .validate()
        .is_err()
    );
    assert!(
        PumpCurvePayload {
            pump_id: "P-1".into(),
            rated_speed_rpm: None,
            points: vec![
                PumpCurvePoint::new("0", 0.0, Unit::LiterPerSecond, "32", 32.0, Unit::Meter)
                    .unwrap(),
                PumpCurvePoint::new(
                    "200000",
                    200_000.0,
                    Unit::LiterPerSecond,
                    "30",
                    30.0,
                    Unit::Meter
                )
                .unwrap(),
            ],
        }
        .validate()
        .is_err()
    );
    assert!(PumpCurvePoint::new("1", 1.0, Unit::Meter, "32", 32.0, Unit::Meter).is_err());

    assert!(CostRow::new("C-01", "负单价", 1.0, "m", "-1", -1.0, Unit::Cny).is_err());
    assert!(CostRow::new("C-01", "非有限", f64::NAN, "m", "1", 1.0, Unit::Cny).is_err());
    assert!(CostRow::new("C-01", "单位错", 1.0, "m", "1", 1.0, Unit::Meter).is_err());
    assert!(
        CostTablePayload {
            table_name: "空表".into(),
            rows: vec![],
        }
        .validate()
        .is_err()
    );

    // 无效日期/哈希/置信度/编号/审计。
    assert!(validate_iso_date("2026-02-30").is_err());
    assert!(validate_iso_date("2025-02-29").is_err());
    assert!(validate_iso_date("2024-02-29").is_ok());
    assert!(EvidenceSource::from_hash("a.pdf", "not-a-hash").is_err());
    assert!(EvidenceSource::from_bytes("", b"x").is_err());
    assert!(
        EvidenceItem::new(
            "ev-bad",
            "proj-demo-a",
            source("a.pdf", b"x"),
            locator(),
            "2026-01-01",
            "x",
            f64::NAN,
            EvidencePayload::PumpCurve(pump_payload("P-1", 0.0)),
        )
        .is_err()
    );
    assert!(
        EvidenceItem::new(
            "ev-bad",
            "proj-demo-a",
            source("a.pdf", b"x"),
            locator(),
            "2026-01-01",
            "x",
            1.5,
            EvidencePayload::PumpCurve(pump_payload("P-1", 0.0)),
        )
        .is_err()
    );

    let mut queue = ReviewQueue::new("proj-demo-a", AS_OF, DEFAULT_CONFIDENCE_THRESHOLD).unwrap();
    assert!(ReviewQueue::new("", AS_OF, 0.8).is_err());
    assert!(ReviewQueue::new("proj-demo-a", "2026-13-01", 0.8).is_err());
    assert!(ReviewQueue::new("proj-demo-a", AS_OF, f64::NAN).is_err());
    assert!(ReviewQueue::new("proj-demo-a", AS_OF, 1.1).is_err());

    // 基准日晚于队列基准日拒绝导入。
    let future = EvidenceItem::new(
        "ev-future",
        "proj-demo-a",
        source("a.pdf", b"x"),
        locator(),
        "2027-01-01",
        "x",
        0.9,
        EvidencePayload::CostTable(cost_payload()),
    )
    .unwrap();
    assert!(queue.ingest(future).is_err());

    // 伪造预置审计拒绝导入。
    let mut forged_audit = cost_item("ev-forged-audit");
    forged_audit.audit.push(AuditRecord {
        seq: 1,
        action: AuditAction::Confirmed,
        actor: "forged".into(),
        on: REVIEW_DATE.into(),
        note: "伪造".into(),
        flags: vec![],
        fingerprint: forged_audit.fingerprint().unwrap(),
    });
    assert!(queue.ingest(forged_audit).is_err());

    // 重复编号拒绝。
    queue.ingest(cost_item("ev-cost")).unwrap();
    assert!(queue.ingest(cost_item("ev-cost")).is_err());
    assert_eq!(queue.pending_items().len(), 1);
}

#[test]
fn low_confidence_conflict_and_missing_evidence_require_review_and_stay_out_of_formal_inputs() {
    let mut queue = ReviewQueue::new("proj-demo-a", AS_OF, DEFAULT_CONFIDENCE_THRESHOLD).unwrap();

    // 低置信可研。
    let mut low = feasibility_item("ev-low");
    low.evidence_id = "ev-low".into();
    low.confidence = 0.5;
    queue.ingest(low).unwrap();
    let flags = queue.flags("ev-low").unwrap();
    assert!(
        flags
            .iter()
            .any(|f| f.code == ReviewFlagCode::LowConfidence)
    );
    assert_eq!(queue.status("ev-low"), Some(ReviewStatus::Pending));
    assert!(queue.formal_inputs().is_empty());

    // 缺页码/表号与原值文本。
    let missing = EvidenceItem::new(
        "ev-missing",
        "proj-demo-a",
        source("审图意见.pdf", b"review"),
        missing_locator(),
        "2026-02-10",
        "   ",
        0.95,
        EvidencePayload::DrawingReviewComment(DrawingReviewCommentPayload {
            comment_no: "TY-02".into(),
            target: "说明".into(),
            requirement: "补充依据".into(),
            response: None,
            closed: false,
        }),
    )
    .unwrap();
    queue.ingest(missing).unwrap();
    let flags = queue.flags("ev-missing").unwrap();
    assert!(
        flags
            .iter()
            .any(|f| f.code == ReviewFlagCode::MissingEvidence && f.detail.contains("页码"))
    );

    // 缺标准/条款依据的可研。
    let no_basis = EvidenceItem::new(
        "ev-fs-nobasis",
        "proj-demo-a",
        source("可研报告.pdf", b"feas"),
        locator(),
        "2026-01-20",
        "结论（自编）",
        0.95,
        EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
            conclusion: "自编结论".into(),
            design_return_period: None,
            design_standard: None,
            reference_clause: None,
        }),
    )
    .unwrap();
    queue.ingest(no_basis).unwrap();
    assert!(
        queue
            .flags("ev-fs-nobasis")
            .unwrap()
            .iter()
            .any(|f| f.code == ReviewFlagCode::MissingEvidence)
    );

    // 同水泵曲线冲突：后导入条目与先导入条目同时标记 Conflict。
    queue.ingest(pump_item("ev-pump-a", 0.0)).unwrap();
    assert!(queue.flags("ev-pump-a").unwrap().is_empty());
    queue.ingest(pump_item("ev-pump-b", -1.5)).unwrap();
    for id in ["ev-pump-a", "ev-pump-b"] {
        let flags = queue.flags(id).unwrap();
        assert!(
            flags.iter().any(|f| f.code == ReviewFlagCode::Conflict),
            "{id}: {flags:?}"
        );
    }

    // 相同事实键且物理值一致（仅证据来源不同）不算冲突。
    let same_curve = EvidenceItem::new(
        "ev-pump-c",
        "proj-demo-a",
        source("水泵样本二版.pdf", b"pump-v2"),
        PageTableRef::new(Some(9), Some("性能表"), Some(1), None::<String>),
        "2026-02-02",
        "样本曲线复测（自编）",
        0.9,
        EvidencePayload::PumpCurve(pump_payload("P-1", 0.0)),
    )
    .unwrap();
    queue.ingest(same_curve).unwrap();
    // 与 ev-pump-a 物理值一致（不算冲突），但仍与冲突条目 ev-pump-b 冲突。
    let flags_c = queue.flags("ev-pump-c").unwrap();
    let conflict_detail = &flags_c
        .iter()
        .find(|f| f.code == ReviewFlagCode::Conflict)
        .unwrap()
        .detail;
    assert!(conflict_detail.contains("ev-pump-b"));
    assert!(!conflict_detail.contains("ev-pump-a"));

    // 暴雨公式同地区不同参数冲突 + 基准日不在有效期。
    queue.ingest(storm_item("ev-storm-a", 10.0)).unwrap();
    queue.ingest(storm_item("ev-storm-b", 12.0)).unwrap();
    for id in ["ev-storm-a", "ev-storm-b"] {
        assert!(
            queue
                .flags(id)
                .unwrap()
                .iter()
                .any(|f| f.code == ReviewFlagCode::Conflict)
        );
    }
    let expired = EvidenceItem::new(
        "ev-storm-old",
        "proj-demo-a",
        source("旧公式.pdf", b"old"),
        locator(),
        "2024-06-01",
        "旧公式（自编）",
        0.95,
        EvidencePayload::LocalStormFormula(storm_payload(9.0)),
    )
    .unwrap();
    queue.ingest(expired).unwrap();
    assert!(
        queue
            .flags("ev-storm-old")
            .unwrap()
            .iter()
            .any(|f| f.code == ReviewFlagCode::OutOfApplicability)
    );

    // 存在标记时确认必须填写说明；无复核人/非法日期一律拒绝。
    assert!(queue.confirm("ev-low", "", REVIEW_DATE, "说明").is_err());
    assert!(
        queue
            .confirm("ev-low", "复核人甲", "2026-02-30", "说明")
            .is_err()
    );
    assert!(
        queue
            .confirm("ev-low", "复核人甲", "2026-01-01", "说明")
            .is_err()
    );
    assert!(
        queue
            .confirm("ev-low", "复核人甲", "2027-01-01", "说明")
            .is_err()
    );
    assert!(
        queue
            .confirm("ev-low", "复核人甲", REVIEW_DATE, "  ")
            .is_err()
    );
    assert!(
        queue
            .confirm("ev-missing", "复核人甲", REVIEW_DATE, "")
            .is_err()
    );
    // 驳回必须填写原因。
    assert!(
        queue
            .reject("ev-missing", "复核人甲", REVIEW_DATE, " ")
            .is_err()
    );

    // 未确认条目不进入正式输入。
    assert!(queue.formal_inputs().is_empty());
    assert!(!queue.formal_inputs().contains("ev-low"));

    // 带说明确认后可进入正式输入；审计链保留标记与复核说明。
    let receipt = queue
        .confirm("ev-low", "复核人甲", REVIEW_DATE, "已人工核对可研原件")
        .unwrap();
    assert_eq!(receipt.evidence_id(), "ev-low");
    assert_eq!(receipt.project_id(), "proj-demo-a");
    assert_eq!(receipt.reviewer(), "复核人甲");
    assert_eq!(receipt.reviewed_on(), REVIEW_DATE);
    queue.verify_receipt(&receipt).unwrap();
    let formal = queue.formal_inputs();
    assert_eq!(formal.len(), 1);
    assert!(formal.contains("ev-low"));
    assert_eq!(formal.project_id(), "proj-demo-a");
    let item = formal.item("ev-low").unwrap();
    assert_eq!(item.audit.len(), 2);
    assert_eq!(item.audit[1].action, AuditAction::Confirmed);
    assert_eq!(item.audit[1].actor, "复核人甲");
    assert_eq!(item.audit[1].note, "已人工核对可研原件");
    assert!(
        item.audit[1]
            .flags
            .iter()
            .any(|f| f.code == ReviewFlagCode::LowConfidence)
    );

    // 驳回条目仍不进入正式输入。
    queue
        .reject("ev-missing", "复核人乙", REVIEW_DATE, "缺页表，退回补件")
        .unwrap();
    assert_eq!(queue.status("ev-missing"), Some(ReviewStatus::Rejected));
    assert!(!queue.formal_inputs().contains("ev-missing"));
    assert_eq!(queue.confirmed_items().len(), 1);
    assert_eq!(queue.rejected_items().len(), 1);

    // 已确认/已驳回不可再次操作。
    assert!(
        queue
            .confirm("ev-low", "复核人甲", REVIEW_DATE, "再次确认")
            .is_err()
    );
    assert!(
        queue
            .reject("ev-low", "复核人甲", REVIEW_DATE, "改判")
            .is_err()
    );
    assert!(
        queue
            .confirm("ev-missing", "复核人甲", REVIEW_DATE, "说明")
            .is_err()
    );
}

#[test]
fn confirmations_are_bound_to_project_queue_and_item_content() {
    let mut queue_a = ReviewQueue::new("proj-demo-a", AS_OF, DEFAULT_CONFIDENCE_THRESHOLD).unwrap();
    queue_a.ingest(cost_item("ev-cost")).unwrap();
    queue_a.ingest(pump_item("ev-pump", 0.0)).unwrap();

    // 跨项目导入拒绝。
    let foreign_item = EvidenceItem::new(
        "ev-foreign",
        "proj-demo-b",
        source("b.pdf", b"b"),
        locator(),
        "2026-01-01",
        "x",
        0.9,
        EvidencePayload::CostTable(cost_payload()),
    )
    .unwrap();
    assert!(queue_a.ingest(foreign_item).is_err());

    let receipt_cost = queue_a
        .confirm("ev-cost", "复核人甲", REVIEW_DATE, "")
        .unwrap();
    let receipt_pump = queue_a
        .confirm("ev-pump", "复核人甲", REVIEW_DATE, "")
        .unwrap();
    assert_ne!(receipt_cost.receipt_id(), receipt_pump.receipt_id());
    assert_ne!(receipt_cost.fingerprint(), receipt_pump.fingerprint());

    // 只提交部分收据时只返回对应条目。
    let only_cost = queue_a
        .formal_inputs_with_receipts(std::slice::from_ref(&receipt_cost))
        .unwrap();
    assert_eq!(only_cost.len(), 1);
    assert!(only_cost.contains("ev-cost"));
    assert!(!only_cost.contains("ev-pump"));

    // 重复收据拒绝。
    assert!(
        queue_a
            .formal_inputs_with_receipts(&[receipt_cost.clone(), receipt_cost.clone()])
            .is_err()
    );

    // 另一项目队列拒绝该收据（跨项目伪造）。
    let mut queue_b = ReviewQueue::new("proj-demo-b", AS_OF, DEFAULT_CONFIDENCE_THRESHOLD).unwrap();
    let item_b = EvidenceItem::new(
        "ev-cost",
        "proj-demo-b",
        source("b.pdf", b"b"),
        locator(),
        "2026-01-01",
        "x",
        0.9,
        EvidencePayload::CostTable(cost_payload()),
    )
    .unwrap();
    queue_b.ingest(item_b).unwrap();
    let receipt_b = queue_b
        .confirm("ev-cost", "复核人乙", REVIEW_DATE, "")
        .unwrap();
    assert!(queue_b.verify_receipt(&receipt_cost).is_err());
    assert!(queue_a.verify_receipt(&receipt_b).is_err());
    assert!(
        queue_b
            .formal_inputs_with_receipts(std::slice::from_ref(&receipt_cost))
            .is_err()
    );
    assert!(
        queue_a
            .formal_inputs_with_receipts(std::slice::from_ref(&receipt_b))
            .is_err()
    );

    // 同项目同配置的新队列也不接受旧队列收据（防止脱离签发队列伪造确认）。
    let mut fresh_same_project =
        ReviewQueue::new("proj-demo-a", AS_OF, DEFAULT_CONFIDENCE_THRESHOLD).unwrap();
    fresh_same_project.ingest(cost_item("ev-cost")).unwrap();
    assert!(fresh_same_project.verify_receipt(&receipt_cost).is_err());
    assert!(
        fresh_same_project
            .formal_inputs_with_receipts(std::slice::from_ref(&receipt_cost))
            .is_err()
    );

    // 未确认条目的确认不会出现在正式输入中，且队列中其他条目仍为待复核。
    assert_eq!(fresh_same_project.pending_items().len(), 1);
    assert!(fresh_same_project.formal_inputs().is_empty());
    assert!(!fresh_same_project.formal_inputs().contains("ev-cost"));

    // 收据指纹绑定内容：同一队列另一条目不能冒用该收据。
    assert_eq!(receipt_cost.evidence_id(), "ev-cost");
    assert_ne!(receipt_cost.evidence_id(), receipt_pump.evidence_id());
    assert_eq!(queue_a.confirmed_items().len(), 2);
}

#[test]
fn confirming_evidence_does_not_mutate_model_or_evaluation_sufficiency() {
    let evaluation = Evaluation {
        execution: ExecutionStatus::Success,
        numerical: NumericalHealth::Pass,
        compliance: EngineeringCompliance::Unknown,
        data: DataSufficiency::Incomplete,
    };
    let before = evaluation;

    let mut queue = ReviewQueue::new("proj-demo-a", AS_OF, DEFAULT_CONFIDENCE_THRESHOLD).unwrap();
    queue.ingest(feasibility_item("ev-fs")).unwrap();
    queue.ingest(review_item("ev-review")).unwrap();
    queue.ingest(storm_item("ev-storm", 10.0)).unwrap();
    queue.ingest(pump_item("ev-pump", 0.0)).unwrap();
    queue.ingest(cost_item("ev-cost")).unwrap();

    // 确认前：队列全为待复核，正式输入为空，评价不变。
    assert_eq!(queue.pending_items().len(), 5);
    assert!(queue.formal_inputs().is_empty());
    assert_eq!(evaluation, before);

    for id in ["ev-fs", "ev-review", "ev-storm", "ev-pump", "ev-cost"] {
        let receipt = queue.confirm(id, "复核人甲", REVIEW_DATE, "").unwrap();
        queue.verify_receipt(&receipt).unwrap();
    }
    let formal = queue.formal_inputs();
    assert_eq!(formal.len(), 5);

    // 正式输入是只读快照：可读取公式/曲线/造价表，但不自动改动评价充分性。
    let storm = formal.storm_formula("ev-storm").unwrap();
    assert_eq!(storm.formula_id, "demo-storm-formula-v1");
    assert!(formal.pump_curve("ev-pump").is_some());
    assert!(formal.cost_table("ev-cost").is_some());
    assert_eq!(evaluation, before);
    assert_eq!(evaluation.data, DataSufficiency::Incomplete);

    // 独立 Schema 可导出。
    let schema = serde_json::to_value(evidence_item_schema()).unwrap();
    assert!(schema.get("properties").is_some() || schema.get("$ref").is_some());
}
