//! Speaker evidence from the browser extension.
//!
//! The extension sees a browser call's page and posts what it shows: who is
//! on the call, who is marked speaking, and whether the user's own tile is
//! marked. This module turns those looks into the same evidence the native
//! reader writes, so the naming pass does not know which producer saw the
//! call:
//!
//! - an extension id is ephemeral and never saved; each person gets a
//!   meeting key (`p1`, `p2`) the first time they are seen;
//! - a participant line is written when someone is first seen, or when what
//!   the page says of them changes;
//! - a floor line is written when the holder changes, or at the same 375 ms
//!   heartbeat the native reader uses;
//! - a name the page shows is cleaned by [`SpeakerName::parse`], and a name
//!   that cleans to nothing leaves the person on the call, unnamed.
//!
//! Wall-clock times from the page are mapped onto the recording clock here.
//! The anchor is the wall time at which the capture clock started, and the
//! first audio's offset on that clock; the extension never guesses recording
//! time. A look before first audio, or more than two seconds outside the
//! recording, writes nothing.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use color_eyre::eyre::{Result, bail};
use serde::Deserialize;

use super::SpeakerName;
use super::evidence::{self, Evidence, Participant, ParticipantKey};

/// The native reader's heartbeat between floor lines while the holder does
/// not change.
const FLOOR_HEARTBEAT_MS: u64 = 375;
/// How far outside the recording a look may be before it is dropped.
const CLOCK_SLACK_MS: u64 = 2_000;
/// The most observations one request may carry.
pub(crate) const MAX_OBSERVATIONS: usize = 20;
/// The most people one look may carry.
pub(crate) const MAX_PARTICIPANTS: usize = 100;
/// The longest extension id this build keeps.
const MAX_ID_CHARS: usize = 256;
/// `meeting::NO_AUDIO_YET`: the writer has not delivered audio yet.
const NO_AUDIO_YET: u64 = u64::MAX;

/// One look at a browser call, as the extension posts it.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObservationSample {
    pub at_ms: u64,
    pub roster: Vec<ObservedTile>,
    #[serde(default)]
    pub floor: Option<String>,
    #[serde(default)]
    pub local_speaking: bool,
}

/// One tile in a look.
#[derive(Clone, Deserialize)]
pub(crate) struct ObservedTile {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub local: bool,
}

// Neither a tile's id nor a name may reach a log line or a panic message.
impl std::fmt::Debug for ObservedTile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ObservedTile(..)")
    }
}

impl std::fmt::Debug for ObservationSample {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ObservationSample")
            .field("at_ms", &self.at_ms)
            .field("roster", &self.roster.len())
            .field("floor", &self.floor.is_some())
            .field("local_speaking", &self.local_speaking)
            .finish()
    }
}

/// What one request came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Appended {
    /// Evidence was considered, and the meeting is recording.
    Recorded,
    /// No meeting is recording.
    NotRecording,
    /// A meeting is recording, but it is not this site's call.
    SiteMismatch,
}

/// Someone the extension has shown, and the meeting key they were given.
#[derive(Clone)]
struct Known {
    /// The extension's ephemeral id. Kept in memory only, never written.
    id: String,
    key: ParticipantKey,
    /// What the evidence last said of them.
    shown: (Option<SpeakerName>, bool),
}

/// The mapping from one recording's extension ids to its evidence keys.
#[derive(Clone)]
struct Mapper {
    people: Vec<Known>,
    next: ParticipantKey,
    /// The holder last written, or `None` before the first floor line.
    last_floor: Option<Option<ParticipantKey>>,
    last_floor_ms: u64,
}

impl Mapper {
    /// A mapper for a meeting whose evidence may already hold people: the
    /// next key follows the highest one saved.
    fn new(directory: &Path) -> Self {
        let next = evidence::read(directory)
            .map(|saved| ParticipantKey::next(&saved))
            .unwrap_or_else(|_| ParticipantKey::next(&[]));
        Self {
            people: Vec::new(),
            next,
            last_floor: None,
            last_floor_ms: 0,
        }
    }

    fn key(&self, id: &str) -> Option<ParticipantKey> {
        self.people
            .iter()
            .find(|person| person.id == id)
            .map(|person| person.key)
    }

    /// Turns one look into lines, updating what is known about the people
    /// on the call. `at_ms` is on the recording clock.
    fn observe(&mut self, sample: &ObservationSample, at_ms: u64) -> Vec<Evidence> {
        if self.last_floor.is_some() && at_ms < self.last_floor_ms {
            // A look older than one already written would make the floor
            // run backwards.
            return Vec::new();
        }
        let mut lines = Vec::new();
        for tile in &sample.roster {
            if tile.id.is_empty() || tile.id.len() > MAX_ID_CHARS {
                continue;
            }
            let name = tile.name.as_deref().and_then(SpeakerName::parse);
            let shown = (name.clone(), tile.local);
            match self.people.iter_mut().find(|person| person.id == tile.id) {
                Some(known) => {
                    if known.shown != shown {
                        known.shown = shown;
                        lines.push(Evidence::Participant(Participant {
                            key: known.key,
                            name,
                            is_local: tile.local,
                            at_ms,
                        }));
                    }
                }
                None => {
                    let key = self.next;
                    self.next = key.following();
                    self.people.push(Known {
                        id: tile.id.clone(),
                        key,
                        shown: (name.clone(), tile.local),
                    });
                    lines.push(Evidence::Participant(Participant {
                        key,
                        name,
                        is_local: tile.local,
                        at_ms,
                    }));
                }
            }
        }

        // A mark on a tile the extension could not identify leaves the
        // floor nobody's, as an unknown id does.
        let holder = sample.floor.as_deref().and_then(|id| self.key(id));
        let changed = self.last_floor != Some(holder);
        let heartbeat = at_ms.saturating_sub(self.last_floor_ms) >= FLOOR_HEARTBEAT_MS;
        if changed || heartbeat {
            self.last_floor = Some(holder);
            self.last_floor_ms = at_ms;
            lines.push(Evidence::Floor {
                at_ms,
                holder,
                local_speaking: sample.local_speaking,
                took_ms: 0,
            });
        }
        lines
    }
}

/// The meeting a browser look can belong to.
struct Active {
    id: u64,
    directory: PathBuf,
    site: Option<String>,
    /// Wall-clock time at which the capture clock started.
    clock_wall_ms: u64,
    /// The writer's first-audio offset on the capture clock, in
    /// microseconds.
    first_audio_us: Arc<AtomicU64>,
    mapper: Mapper,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
static NEXT_MEETING: AtomicU64 = AtomicU64::new(1);

/// Holds the recording a browser look may add evidence to, until it is
/// dropped when capture stops. Only one meeting records at a time, so a new
/// one replaces the last.
pub(crate) struct ActiveMeeting {
    id: u64,
}

impl ActiveMeeting {
    pub(crate) fn start(
        directory: &Path,
        site: Option<String>,
        clock_wall_ms: u64,
        first_audio_us: Arc<AtomicU64>,
    ) -> Self {
        let id = NEXT_MEETING.fetch_add(1, Ordering::Relaxed);
        let active = Active {
            id,
            directory: directory.to_path_buf(),
            site,
            clock_wall_ms,
            first_audio_us,
            mapper: Mapper::new(directory),
        };
        *lock() = Some(active);
        Self { id }
    }
}

impl Drop for ActiveMeeting {
    fn drop(&mut self) {
        let mut active = lock();
        if active.as_ref().is_some_and(|meeting| meeting.id == self.id) {
            *active = None;
        }
    }
}

fn lock() -> std::sync::MutexGuard<'static, Option<Active>> {
    ACTIVE.lock().unwrap_or_else(|error| error.into_inner())
}

/// Adds the looks in one request to the active meeting's evidence. `site`
/// must match the call the meeting records; anything else is ignored and
/// answers `recording: false`, so a browser tab never feeds another call.
pub(crate) fn append(site: &str, observations: &[ObservationSample]) -> Result<Appended> {
    if observations.len() > MAX_OBSERVATIONS {
        bail!("too many browser speaker observations");
    }
    let mut active = lock();
    let Some(meeting) = active.as_mut() else {
        return Ok(Appended::NotRecording);
    };
    if meeting.site.as_deref() != Some(site) {
        return Ok(Appended::SiteMismatch);
    }
    record(meeting, observations)?;
    Ok(Appended::Recorded)
}

/// The part of [`append`] that does not touch the registry, so the clock
/// and the mapping are tested without a global meeting.
fn record(meeting: &mut Active, observations: &[ObservationSample]) -> Result<()> {
    let first_audio = meeting.first_audio_us.load(Ordering::Acquire);
    if first_audio == NO_AUDIO_YET {
        // The recording clock has no zero yet. The extension keeps sending;
        // the roster is read again once audio arrives.
        return Ok(());
    }
    let now = crate::desktop::events::now_ms();
    let audio_start = meeting.clock_wall_ms.saturating_add(first_audio / 1000);
    let current = now.saturating_sub(audio_start);
    let mut mapper = meeting.mapper.clone();
    let mut lines = Vec::new();
    for sample in observations {
        if sample.roster.len() > MAX_PARTICIPANTS {
            bail!("too many browser call participants");
        }
        if sample.at_ms.saturating_add(CLOCK_SLACK_MS) < audio_start
            || sample.at_ms > now.saturating_add(CLOCK_SLACK_MS)
        {
            continue;
        }
        let at_ms = sample.at_ms.saturating_sub(audio_start).min(current);
        lines.extend(mapper.observe(sample, at_ms));
    }
    if !lines.is_empty() {
        evidence::append(&meeting.directory, &lines)?;
        meeting.mapper = mapper;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    static SERIAL: Mutex<()> = Mutex::new(());

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "hex-browser-speakers-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn tile(id: &str, name: Option<&str>, local: bool) -> ObservedTile {
        ObservedTile {
            id: id.into(),
            name: name.map(str::to_owned),
            local,
        }
    }

    fn sample(at_ms: u64, roster: Vec<ObservedTile>, floor: Option<&str>) -> ObservationSample {
        ObservationSample {
            at_ms,
            roster,
            floor: floor.map(str::to_owned),
            local_speaking: false,
        }
    }

    fn key(saved: &str) -> ParticipantKey {
        ParticipantKey::try_from(saved.to_owned()).unwrap()
    }

    fn participant(saved: &str, name: Option<&str>, local: bool, at_ms: u64) -> Evidence {
        Evidence::Participant(Participant {
            key: key(saved),
            name: name.and_then(SpeakerName::parse),
            is_local: local,
            at_ms,
        })
    }

    fn floor(at_ms: u64, holder: Option<&str>) -> Evidence {
        Evidence::Floor {
            at_ms,
            holder: holder.map(key),
            local_speaking: false,
            took_ms: 0,
        }
    }

    fn meeting(name: &str) -> (PathBuf, Active, Arc<AtomicU64>) {
        let directory = folder(name);
        let first_audio = Arc::new(AtomicU64::new(NO_AUDIO_YET));
        let active = Active {
            id: 1,
            directory: directory.clone(),
            site: Some("meet.google.com".into()),
            clock_wall_ms: 1_000_000,
            first_audio_us: first_audio.clone(),
            mapper: Mapper::new(&directory),
        };
        (directory, active, first_audio)
    }

    #[test]
    fn a_first_look_names_people_in_order_and_gives_the_floor() {
        let mut mapper = Mapper::new(&folder("first-look"));
        let lines = mapper.observe(
            &sample(
                1_200,
                vec![
                    tile("tab1:tile-7", Some("Priya Nair"), false),
                    tile("tab1:self", Some("Stefan"), true),
                ],
                Some("tab1:tile-7"),
            ),
            1_200,
        );
        assert_eq!(
            lines,
            vec![
                participant("p1", Some("Priya Nair"), false, 1_200),
                participant("p2", Some("Stefan"), true, 1_200),
                floor(1_200, Some("p1")),
            ]
        );
    }

    #[test]
    fn a_name_change_keeps_the_key_and_writes_again() {
        let mut mapper = Mapper::new(&folder("name-change"));
        mapper.observe(
            &sample(0, vec![tile("p1", Some("Priya Nair"), false)], None),
            0,
        );
        let lines = mapper.observe(
            &sample(1_000, vec![tile("p1", Some("Priya Patel"), false)], None),
            1_000,
        );
        assert_eq!(
            lines,
            vec![
                participant("p1", Some("Priya Patel"), false, 1_000),
                floor(1_000, None),
            ]
        );
    }

    #[test]
    fn an_unusable_name_still_counts_the_person() {
        let mut mapper = Mapper::new(&folder("bad-name"));
        let lines = mapper.observe(
            &sample(0, vec![tile("p1", Some("\u{0}\u{1}"), false)], None),
            0,
        );
        assert_eq!(
            lines,
            vec![participant("p1", None, false, 0), floor(0, None)]
        );
    }

    #[test]
    fn duplicate_names_get_distinct_keys() {
        let mut mapper = Mapper::new(&folder("duplicates"));
        let lines = mapper.observe(
            &sample(
                0,
                vec![
                    tile("p1", Some("Alex Kim"), false),
                    tile("p2", Some("Alex Kim"), false),
                ],
                None,
            ),
            0,
        );
        assert_eq!(
            lines,
            vec![
                participant("p1", Some("Alex Kim"), false, 0),
                participant("p2", Some("Alex Kim"), false, 0),
                floor(0, None),
            ]
        );
    }

    #[test]
    fn an_unchanged_floor_is_written_at_the_heartbeat_only() {
        let mut mapper = Mapper::new(&folder("heartbeat"));
        let roster = vec![tile("p1", Some("Priya"), false)];
        assert_eq!(
            mapper.observe(&sample(0, roster.clone(), Some("p1")), 0),
            vec![
                participant("p1", Some("Priya"), false, 0),
                floor(0, Some("p1")),
            ]
        );
        assert_eq!(
            mapper.observe(&sample(374, roster.clone(), Some("p1")), 374),
            vec![]
        );
        assert_eq!(
            mapper.observe(&sample(375, roster.clone(), Some("p1")), 375),
            vec![floor(375, Some("p1"))]
        );
        assert_eq!(
            mapper.observe(&sample(1_000, roster, None), 1_000),
            vec![floor(1_000, None)]
        );
    }

    #[test]
    fn a_mark_on_an_unknown_tile_leaves_the_floor_nobody_s() {
        let mut mapper = Mapper::new(&folder("unknown-holder"));
        let lines = mapper.observe(
            &sample(0, vec![tile("p1", Some("Priya"), false)], Some("gone")),
            0,
        );
        assert_eq!(
            lines,
            vec![participant("p1", Some("Priya"), false, 0), floor(0, None),]
        );
    }

    #[test]
    fn the_local_tile_can_hold_the_floor() {
        let mut mapper = Mapper::new(&folder("local-floor"));
        let lines = mapper.observe(
            &sample(0, vec![tile("self", Some("Stefan"), true)], Some("self")),
            0,
        );
        assert_eq!(
            lines,
            vec![
                participant("p1", Some("Stefan"), true, 0),
                floor(0, Some("p1")),
            ]
        );
    }

    #[test]
    fn an_older_look_never_runs_the_floor_backwards() {
        let mut mapper = Mapper::new(&folder("backwards"));
        mapper.observe(
            &sample(1_000, vec![tile("p1", Some("Priya"), false)], Some("p1")),
            1_000,
        );
        assert_eq!(
            mapper.observe(
                &sample(500, vec![tile("p1", Some("Priya"), false)], None),
                500
            ),
            vec![]
        );
    }

    #[test]
    fn a_saved_meeting_continues_after_its_highest_key() {
        let directory = folder("continue");
        evidence::append(&directory, &[participant("p3", Some("Dana"), false, 0)]).unwrap();
        let mut mapper = Mapper::new(&directory);
        let lines = mapper.observe(&sample(0, vec![tile("p9", Some("Priya"), false)], None), 0);
        assert_eq!(
            lines,
            vec![participant("p4", Some("Priya"), false, 0), floor(0, None)]
        );
    }

    #[test]
    fn a_look_before_first_audio_writes_nothing() {
        let (directory, mut active, _audio) = meeting("before-audio");
        record(
            &mut active,
            &[sample(
                1_001_000,
                vec![tile("p1", Some("Priya"), false)],
                Some("p1"),
            )],
        )
        .unwrap();
        assert!(evidence::read(&directory).unwrap().is_empty());
    }

    #[test]
    fn wall_clock_maps_onto_the_recording_clock() {
        let (directory, mut active, audio) = meeting("clock");
        audio.store(500_000, Ordering::Release);
        let now = crate::desktop::events::now_ms();
        record(
            &mut active,
            &[sample(
                now,
                vec![tile("p1", Some("Priya"), false)],
                Some("p1"),
            )],
        )
        .unwrap();
        let saved = evidence::read(&directory).unwrap();
        assert!(matches!(
            saved.first(),
            Some(Evidence::Participant(Participant { at_ms, .. })) if *at_ms > 0
        ));
    }

    #[test]
    fn a_look_far_outside_the_recording_writes_nothing() {
        let (directory, mut active, audio) = meeting("outside");
        audio.store(0, Ordering::Release);
        let now = crate::desktop::events::now_ms();
        active.clock_wall_ms = now;
        record(
            &mut active,
            &[sample(
                now.saturating_sub(10_000),
                vec![tile("p1", Some("Priya"), false)],
                Some("p1"),
            )],
        )
        .unwrap();
        assert!(evidence::read(&directory).unwrap().is_empty());
    }

    #[test]
    fn another_site_is_ignored() {
        let _guard = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        let directory = folder("site");
        let guard = ActiveMeeting::start(
            &directory,
            Some("meet.google.com".into()),
            1_000_000,
            Arc::new(AtomicU64::new(0)),
        );
        let result = append(
            "teams.microsoft.com",
            &[sample(
                crate::desktop::events::now_ms(),
                vec![tile("p1", Some("Priya"), false)],
                Some("p1"),
            )],
        )
        .unwrap();
        assert_eq!(result, Appended::SiteMismatch);
        assert!(evidence::read(&directory).unwrap().is_empty());
        drop(guard);
    }

    #[test]
    fn no_active_meeting_is_not_recording() {
        let _guard = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        *lock() = None;
        assert_eq!(
            append("meet.google.com", &[]).unwrap(),
            Appended::NotRecording
        );
    }

    #[test]
    fn a_new_meeting_replaces_the_last_and_dropping_it_clears_the_slot() {
        let _guard = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        let first_directory = folder("replace-first");
        let second_directory = folder("replace-second");
        let first = ActiveMeeting::start(
            &first_directory,
            Some("meet.google.com".into()),
            1_000_000,
            Arc::new(AtomicU64::new(0)),
        );
        let second = ActiveMeeting::start(
            &second_directory,
            Some("meet.google.com".into()),
            1_000_000,
            Arc::new(AtomicU64::new(0)),
        );
        drop(first);
        assert!(lock().is_some());
        drop(second);
        assert!(lock().is_none());
    }
}
