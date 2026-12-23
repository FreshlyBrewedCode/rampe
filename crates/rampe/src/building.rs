//! Building a release from its source on this computer, and the permission for that.

use std::io::Write;

use clap::Args;
use rampe_core::model::{Id, SourceBuild, Target};
use rampe_core::release::Release;
use rampe_core::report::Effort;
use rampe_core::run::{self, Limits, Outcome};
use rampe_core::source::TrustedSource;
use rampe_core::store::{ReleaseRef, State, Store};
use rampe_core::{Error, Kind, Result};

use crate::Signals;
use crate::network;
use crate::output::{self, Output};

#[derive(Args)]
pub struct Build {
    /// An id or the start of one.
    release: String,
    /// Start over, also if it was built already.
    #[arg(long)]
    again: bool,
    /// Don't tell the build server that the release is from if the build fails.
    #[arg(long)]
    no_report: bool,
}

pub struct Wish {
    pub again: bool,
    pub no_report: bool,
    pub json: bool,
}

/// What came of a wish to have something built.
pub struct Built {
    /// Not if it was here already.
    pub new: bool,
    /// The run with its log. None if nothing had to run.
    pub run: Option<Id>,
}

pub fn build(store: &Store, args: Build, json: bool) -> Result<Output> {
    let found = store.find(&args.release)?;
    let source = store.trusted(&found.source)?;
    let release = source.release(&found.app, &found.release)?;
    let wish = Wish {
        again: args.again,
        no_report: args.no_report,
        json,
    };
    let built = make(store, &source, &release, None, &wish, &Signals::watch()?)?;
    Ok(output::built(store, &release, &built))
}

/// Gets the source if it isn't here, says what is about to run and builds. Only if building is
/// allowed, which is asked before anything is downloaded.
pub fn make(
    store: &Store,
    source: &TrustedSource,
    release: &Release,
    action: Option<&Id>,
    wish: &Wish,
    signals: &Signals,
) -> Result<Built> {
    let target = Target::current();
    let name = ReleaseRef::from(release);
    if store.check_making(source, release, &target)? && !wish.again {
        return Ok(Built {
            new: false,
            run: None,
        });
    }
    network::download_source(store, release)?;
    if let Some(says) = release.record().buildable(&target) {
        tell(&name, says, action);
    }
    signals.hold();
    let stopped = || signals.has_stopped();
    let failed = |what: &str| Error::new(Kind::BuildFailed, format!("building {name} {what}"));
    let making = store.start_making(source, release, &target, wish.again, &|| !stopped());
    let making = match making {
        Err(_) if stopped() => return Err(failed("was stopped before it began")),
        other => other?,
    };
    // Another one has built it since.
    let Some(making) = making else {
        signals.let_go();
        return Ok(Built {
            new: false,
            run: None,
        });
    };
    let echo = (!wish.json).then(|| Box::new(std::io::stderr()) as Box<dyn Write + Send>);
    let result =
        run::build(store, making, wish.no_report, Limits::default(), echo).and_then(|running| {
            running
                .map(|running| running.wait(&signals.stop))
                .transpose()
        });
    // A report that isn't sent now goes with the next run or sync.
    signals.let_go();
    // Also if it couldn't be started: whoever published it needs to hear that.
    let sent = network::send_waiting(store, release.source(), Effort::Waiting);
    // Whatever came of it, somebody has said that nothing goes on.
    if stopped() {
        let what = match store.state(release, &target) {
            State::BuiltHere => "had ended well when it was stopped, so what it made is here",
            _ => "was stopped, and nothing of it is left",
        };
        let run = result.ok().flatten().map(|record| record.run);
        let run = run.map_or_else(String::new, |run| format!(" (recorded as run {run})"));
        return Err(failed(&format!("{what}{run}")));
    }
    sent?;
    let Some(record) = result? else {
        return Ok(Built {
            new: true,
            run: None,
        });
    };
    let id = &record.run;
    let see = format!("`rampe runs show {id}` has the end of what it said");
    match &record.outcome {
        outcome if outcome.is_success() => Ok(Built {
            new: true,
            run: Some(id.clone()),
        }),
        Outcome::Exited { code } => Err(failed(&format!("failed with exit status {code}. {see}"))),
        Outcome::Killed { signal } => Err(failed(&format!("was ended by signal {signal}. {see}"))),
        _ => Err(failed(&format!("failed. {see}"))),
    }
}

/// The commands that somebody has just asked for, before the first one runs. With an `action`,
/// that is the only one that is going to be started.
fn tell(name: &ReleaseRef, says: &SourceBuild, action: Option<&Id>) {
    let text = output::commands(name, says, action);
    eprint!("{}", output::printable(&text));
}
