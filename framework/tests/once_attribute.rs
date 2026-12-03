use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;

#[derive(Default)]
struct Lookups(AtomicUsize);

#[laravel::once]
async fn find_user(id: u64, (first, last): (String, String)) -> laravel::Result<String> {
    laravel::resolve::<Lookups>().await?.0.fetch_add(1, Ordering::SeqCst);

    Ok(format!("{id}: {first} {last}"))
}

#[laravel::once]
async fn failing(attempt: u8) -> Result<u8, String> {
    laravel::resolve::<Lookups>()
        .await
        .unwrap()
        .0
        .fetch_add(1, Ordering::SeqCst);

    if attempt == 0 {
        Err("no".to_owned())
    } else {
        Ok(attempt)
    }
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_services(|services| {
            services.instance(Lookups::default());
        })
        .create()
}

async fn lookups(app: &Application) -> usize {
    app.resolve::<Lookups>().await.0.load(Ordering::SeqCst)
}

#[tokio::test]
async fn arguments_are_the_key() {
    let app = app();

    app.scope(async || {
        let taylor = || ("Taylor".to_owned(), "Otwell".to_owned());
        assert_eq!(find_user(1, taylor()).await.unwrap(), "1: Taylor Otwell");
        assert_eq!(find_user(1, taylor()).await.unwrap(), "1: Taylor Otwell");
        assert_eq!(find_user(2, taylor()).await.unwrap(), "2: Taylor Otwell");
        assert_eq!(
            find_user(1, ("Jess".to_owned(), "Archer".to_owned())).await.unwrap(),
            "1: Jess Archer"
        );
    })
    .await;

    assert_eq!(lookups(&app).await, 3);
}

#[tokio::test]
async fn errors_are_remembered_too() {
    let app = app();

    app.scope(async || {
        assert_eq!(failing(0).await, Err("no".to_owned()));
        assert_eq!(failing(0).await, Err("no".to_owned()));
        assert_eq!(failing(3).await, Ok(3));
    })
    .await;

    assert_eq!(lookups(&app).await, 2);
}

#[derive(Clone, Debug, PartialEq)]
struct Team(usize);

impl Team {
    #[laravel::once]
    async fn current() -> laravel::Result<Self> {
        let lookups = laravel::resolve::<Lookups>().await?;

        Ok(Self(lookups.0.fetch_add(1, Ordering::SeqCst) + 1))
    }
}

#[tokio::test]
async fn associated_functions_can_name_self() {
    let app = app();

    app.scope(async || {
        assert_eq!(Team::current().await.unwrap(), Team(1));
        assert_eq!(Team::current().await.unwrap(), Team(1));
    })
    .await;
}

macro_rules! lookup {
    ($name:ident, $key:tt) => {
        #[laravel::once]
        async fn $name(key: $key) -> String {
            key.to_string()
        }
    };
}

lookup!(lookup_by_id, u64);

#[tokio::test]
async fn a_macro_can_define_a_memoized_function() {
    let app = app();

    app.scope(async || assert_eq!(lookup_by_id(7).await, "7")).await;
}

#[laravel::once]
async fn slow_team() -> laravel::Result<String> {
    laravel::resolve::<Lookups>().await?.0.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok("team".to_owned())
}

#[tokio::test]
async fn a_caller_that_stops_waiting_leaves_the_computation_to_the_others() {
    let app = app();

    app.scope(async || {
        let impatient = tokio::time::timeout(Duration::from_millis(20), slow_team());
        let patient = async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            slow_team().await
        };
        let (impatient, patient) = tokio::join!(impatient, patient);

        assert!(impatient.is_err(), "the first caller stopped waiting");
        assert_eq!(patient.unwrap(), "team");
    })
    .await;

    assert_eq!(lookups(&app).await, 1);
}

struct Released(Arc<AtomicUsize>);

impl Drop for Released {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Releases(Arc<AtomicUsize>);

#[laravel::once]
async fn hanging_team() -> laravel::Result<String> {
    let held = Released(laravel::resolve::<Releases>().await?.0.clone());
    let context = laravel::context::Context::current();
    tokio::time::sleep(Duration::from_secs(3600)).await;
    drop((held, context));

    Ok("team".to_owned())
}

#[tokio::test]
async fn a_computation_every_caller_stops_waiting_for_is_dropped() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_services(|services| {
            services.instance(Releases::default());
        })
        .create();
    let releases = app.resolve::<Releases>().await.0.clone();

    app.scope(async || {
        let abandoned = tokio::time::timeout(Duration::from_millis(20), hanging_team()).await;
        assert!(abandoned.is_err(), "the caller stopped waiting");
    })
    .await;

    assert_eq!(
        releases.load(Ordering::SeqCst),
        1,
        "the computation and the context it holds are dropped with their last caller"
    );
}
