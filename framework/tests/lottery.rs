use laravel::Application;
use laravel::feature::{HasFeatures, ScopeKey, flag};
use laravel::lottery::Lottery;

const NEVER: Lottery = Lottery::odds(0, 1);
const ALWAYS: Lottery = Lottery::odds(1, 1);

struct Visitor(u64);

impl HasFeatures for Visitor {
    fn feature_key(&self) -> ScopeKey {
        ScopeKey::new("visitors", self.0)
    }
}

#[flag]
fn sampled(_visitor: &Visitor) -> bool {
    NEVER.draw()
}

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
}

async fn draws(app: &Application, lottery: Lottery, count: usize) -> Vec<bool> {
    app.scope(async || (0..count).map(|_| lottery.draw()).collect()).await
}

#[test]
fn draws_outside_an_application_follow_the_odds() {
    assert!((0..100).all(|_| ALWAYS.draw()));
    assert!((0..100).all(|_| !NEVER.draw()));
    assert!(
        (0..100).all(|_| !Lottery::odds(1, 0).draw()),
        "odds out of zero never win"
    );
}

#[tokio::test]
async fn always_win_wins_every_draw_until_results_are_determined_normally() {
    let app = app();
    app.scope(async || Lottery::always_win()).await;

    assert_eq!(draws(&app, NEVER, 3).await, [true; 3]);
    assert_eq!(draws(&app, Lottery::odds(1, 0), 1).await, [true]);

    app.scope(async || Lottery::determine_results_normally()).await;
    assert_eq!(draws(&app, NEVER, 3).await, [false; 3]);
}

#[tokio::test]
async fn fixed_results_come_in_order_then_draws_follow_the_odds() {
    let app = app();
    app.scope(async || Lottery::fix([true, false, true])).await;

    assert_eq!(draws(&app, NEVER, 2).await, [true, false]);
    assert_eq!(draws(&app, ALWAYS, 1).await, [true]);
    assert_eq!(draws(&app, NEVER, 2).await, [false, false], "the fixed results ran out");
    assert_eq!(draws(&app, ALWAYS, 2).await, [true, true]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_application_decides_its_own_draws() {
    let (winner, loser, untouched) = (app(), app(), app());
    winner.scope(async || Lottery::always_win()).await;
    loser.scope(async || Lottery::always_lose()).await;

    let (wins, losses, normal) = tokio::join!(
        draws(&winner, NEVER, 50),
        draws(&loser, ALWAYS, 50),
        draws(&untouched, NEVER, 50),
    );

    assert_eq!(wins, [true; 50]);
    assert_eq!(losses, [false; 50]);
    assert_eq!(normal, [false; 50]);
    assert!(
        ALWAYS.draw() && !NEVER.draw(),
        "draws outside an application follow the odds"
    );
}

#[tokio::test]
async fn features_draw_from_their_applications_lottery() -> laravel::Result<()> {
    let app = app();
    app.scope(async || Lottery::always_win()).await;

    let active = app.scope(async || Visitor(1).features().active(sampled).await).await?;

    assert!(active);
    Ok(())
}
