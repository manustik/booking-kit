use booking_examples::{Vertical, run};

#[tokio::test]
async fn every_vertical_runs_on_sqlite_and_matches_documented_markers() {
    let expectations: &[(Vertical, &[&str])] = &[
        (
            Vertical::Hotel,
            &[
                "capacity 4",
                "available=true remaining_units=4",
                "outside_schedule",
                "insufficient_capacity",
                "insufficient_capacity (3 of 4 units already booked)",
                "booking.cancelled",
                "total_cents=25080",
            ],
        ),
        (
            Vertical::Salon,
            &[
                "buffer_after=10m",
                "07:00Z, 07:15Z",
                "09:15Z (10 slots)",
                "next available starts after booking + 10m buffer: 08:00Z",
                "booking.rescheduled",
                "\"rescheduled\":true",
            ],
        ),
        (
            Vertical::Restaurant,
            &[
                "capacity 3",
                "18:00Z, 18:15Z",
                "19:30Z (7 slots)",
                "outside_schedule",
                "units=2",
                "insufficient_capacity",
                "remaining_units=1",
            ],
        ),
        (
            Vertical::Court,
            &[
                "min_duration=60m",
                "max_duration=90m",
                "16:00Z, 16:30Z, 17:00Z, 17:30Z",
                "back-to-back",
                "insufficient_capacity",
                "duration_not_allowed",
                "find_slots 60m every 30m between 18:00 and 20:00 local -> 16:00Z (1 slots)",
            ],
        ),
        (
            Vertical::Rental,
            &[
                "capacity 2",
                "max_advance=90 days",
                "advance_violation",
                "remaining_units=0",
                "hold.released",
                "booking.cancelled",
            ],
        ),
    ];

    for (vertical, markers) in expectations {
        let report = run(*vertical)
            .await
            .unwrap_or_else(|error| panic!("{vertical} example failed: {error}"));
        assert_eq!(report.vertical, *vertical);
        assert!(report.steps.len() >= 5, "{vertical}: too few steps");
        let text = report.render();
        for marker in *markers {
            assert!(
                text.contains(marker),
                "{vertical}: expected marker {marker:?} in:\n{text}"
            );
        }
    }
}
