//! What the screens have read, kept apart for each domain.
//!
//! A load belongs to the domain it was started for: its operation is held beside that domain's result, so an answer that
//! comes after the window has gone on to another domain is kept for its own one and never shown under the other. What
//! has been typed for a domain, and a change in progress on it, are held in the same place.
//!
//! [`Kept`] is what the screens about one domain hold for it. [`Every`] is a screen about every domain: it reads each
//! one on its own, so a change reads again only the domains it affects.

use crate::domains::Row;
use crate::health::Health;
use crate::runner::{describe, sentence_for, Message, Operation};
use crate::settings::Settings;
use crate::site::{Home, Site};
use crate::{domains, send_as, sending, settings, Dialogs, State};
use cmail::config::KEYS;
use cmail::domains::Entry;
use cmail::error::Result;
use cmail::send_as::Guide;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

/// What one screen shows for a domain, and the load that will replace it.
pub struct Load<T> {
    /// None until the screen is first shown, and again once a change has made it old.
    pub state: Option<State<T>>,
    pub running: Option<Operation<T>>,
}

impl<T> Default for Load<T> {
    fn default() -> Load<T> {
        Load { state: None, running: None }
    }
}

impl<T> Load<T> {
    pub fn start(&mut self, operation: Operation<T>) {
        (self.state, self.running) = (Some(State::Loading), Some(operation));
    }

    /// Take the answer, once there is one.
    pub fn finished(&mut self, dialog: &mut Dialogs) {
        if let Some(answer) = crate::finished(&mut self.running, dialog) {
            self.state = Some(answer.map_or_else(State::Failed, State::Loaded));
        }
    }

    /// Read again when next shown. A load in progress goes too: its answer can be from before the change.
    pub fn forget(&mut self) {
        (self.state, self.running) = (None, None);
    }

    pub fn unread(&self) -> bool {
        self.state.is_none()
    }

    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    pub fn shown(&self) -> &State<T> {
        self.state.as_ref().unwrap_or(&State::Loading)
    }

    pub fn waiting(&self) -> Option<String> {
        self.running.as_ref().and_then(Operation::waiting)
    }

    pub fn stop_waiting(&self) {
        self.running.iter().for_each(Operation::stop_waiting);
    }
}

/// What the screens about one domain hold for it.
#[derive(Default)]
pub struct Kept {
    pub health: Load<Health>,
    /// Whether the checks were started offline.
    pub offline: bool,
    pub settings: Load<Settings>,
    /// A change to the settings, which loads them again when it ends.
    pub changing: Option<Operation<Settings>>,
    /// That change is an import, which is not about this domain.
    pub importing: bool,
    /// What has been typed on the Settings screen.
    pub form: settings::Form,
    /// The Sending screen: its plan, what has been typed into it, and what it is doing.
    pub sending: sending::Page,
    pub send_as: Load<Guide>,
    /// The steps ticked on the Send as screen.
    pub ticks: send_as::Ticks,
}

impl Kept {
    /// The domain's settings have changed, so what was read with the old ones goes. What was typed stays, and so does a
    /// change in progress.
    pub fn forget(&mut self) {
        self.sending.forget_plan();
        self.forget_but_sending();
    }

    /// [`Kept::forget`] after the Sending screen itself changed them: it reads its plan again and says what it did.
    pub fn forget_but_sending(&mut self) {
        self.health.forget();
        self.send_as.forget(); // its steps name the settings
        if self.changing.is_none() {
            self.settings.forget();
        }
    }
}

/// What a screen about every domain reads for one of them.
pub trait Part: Sized {
    type Screen;

    /// The screen, from each domain in the order they are listed and its part, None while it is being read.
    fn join(parts: &[(&Site, Option<&Self>)]) -> State<Self::Screen>;

    /// The lines that the load reported, for a part that shows them.
    fn reported(&mut self, _lines: Vec<String>) {}

    /// The part of a domain whose load stopped with `error`. None when the screen cannot say it for one domain.
    fn stopped(_error: String) -> Option<Self> {
        None
    }
}

/// The part of each domain, once every one has been read: for a screen that shows them only together.
pub fn all<'a, T>(parts: &[(&Site, Option<&'a T>)]) -> Option<Vec<&'a T>> {
    parts.iter().map(|(_, part)| *part).collect()
}

/// A screen about every configured domain.
pub struct Every<T: Part> {
    /// The domains it is about, in the order it shows them.
    domains: Vec<Site>,
    /// What was read for each of them.
    parts: HashMap<Site, T>,
    /// Each domain being read.
    pub running: Vec<(Site, Operation<T>)>,
    /// What the screen shows. None until it is first shown, and again once a change has made it old.
    pub state: Option<State<T::Screen>>,
}

impl<T: Part> Default for Every<T> {
    fn default() -> Every<T> {
        Every { domains: Vec::new(), parts: HashMap::new(), running: Vec::new(), state: None }
    }
}

impl<T: Part> Every<T> {
    /// Read each of `entries` that has no part yet and is not being read, with the operation that `read` starts. An error
    /// is why the domains could not be listed.
    pub fn load(&mut self, entries: Result<Vec<Entry>>, mut read: impl FnMut(Entry) -> Operation<T>) {
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                *self = Every { state: Some(State::Failed(describe(&error))), ..Every::default() };
                return;
            }
        };
        self.domains = entries.iter().map(Site::from).collect();
        self.parts.retain(|site, _| self.domains.contains(site));
        self.running.retain(|(site, _)| self.domains.contains(site));
        for entry in entries {
            let site = Site::from(&entry);
            if !self.parts.contains_key(&site) && !self.running.iter().any(|(reading, _)| *reading == site) {
                self.running.push((site, read(entry)));
            }
        }
        self.state = Some(State::Loading);
        self.settle();
    }

    /// Take what has ended.
    pub fn finished(&mut self) {
        if self.running.is_empty() {
            return;
        }
        let (mut broken, mut is_new) = (None, false);
        for (site, operation) in std::mem::take(&mut self.running) {
            match operation.poll() {
                None => self.running.push((site, operation)),
                // A load asks nothing; dropping a question answers no.
                Some(Message::Ask(_)) => self.running.push((site, operation)),
                Some(Message::Done(Ok(mut part), lines)) => {
                    part.reported(lines);
                    self.parts.insert(site, part);
                    is_new = true;
                }
                Some(Message::Done(Err(error), _)) => match T::stopped(describe(&error)) {
                    Some(part) => {
                        self.parts.insert(site, part);
                        is_new = true;
                    }
                    None => broken = Some(describe(&error)),
                },
            }
        }
        match broken {
            Some(error) if self.state.is_some() => {
                (self.running, self.state) = (Vec::new(), Some(State::Failed(error)))
            }
            _ if is_new => self.settle(),
            _ => {}
        }
    }

    /// Show what has been read, unless a part was forgotten since the last load: the next one reads it.
    fn settle(&mut self) {
        if self.state.is_some() {
            let parts: Vec<_> = self.domains.iter().map(|site| (site, self.parts.get(site))).collect();
            self.state = Some(T::join(&parts));
        }
    }

    /// Read `site` again at the next load, as a change has made its part old or it is a new domain.
    pub fn forget(&mut self, site: &Site) {
        self.parts.remove(site);
        self.running.retain(|(reading, _)| reading != site);
        self.state = None;
    }

    /// Read every domain again at the next load.
    pub fn clear(&mut self) {
        *self = Every::default();
    }

    /// Keep `part`, which a change read after it. The next load shows it.
    pub fn put(&mut self, site: Site, part: T) {
        self.running.retain(|(reading, _)| *reading != site);
        self.parts.insert(site, part);
    }

    pub fn parts(&self) -> &HashMap<Site, T> {
        &self.parts
    }

    pub fn unread(&self) -> bool {
        self.state.is_none()
    }

    pub fn busy(&self) -> bool {
        !self.running.is_empty()
    }

    /// Whether `domain` is being read, or any of them without one.
    pub fn is_reading(&self, domain: Option<&str>) -> bool {
        self.running.iter().any(|(site, _)| domain.is_none_or(|domain| site.domain() == domain))
    }

    /// Whether `domain` was not configured yet when the domains were last listed.
    pub fn misses(&self, domain: Option<&str>) -> bool {
        let is_listed = |domain: &str| self.domains.iter().any(|site| site.domain() == domain);
        !self.domains.is_empty() && domain.is_some_and(|domain| !is_listed(domain))
    }

    pub fn shown(&self) -> &State<T::Screen> {
        self.state.as_ref().unwrap_or(&State::Loading)
    }

    /// The loads that wait for something.
    fn waits(&self) -> impl Iterator<Item = &Operation<T>> {
        self.running.iter().map(|(_, operation)| operation).filter(|operation| operation.waiting().is_some())
    }

    pub fn waiting(&self) -> Option<String> {
        self.waits().next().and_then(Operation::waiting)
    }

    pub fn stop_waiting(&self) {
        self.waits().for_each(Operation::stop_waiting);
    }
}

impl Every<Row> {
    /// Show and keep `fresh` rows, which the recheck read, without loading any domain again.
    pub fn merge(&mut self, fresh: &[Row]) {
        domains::merge(self.parts.values_mut(), fresh);
        if matches!(self.state, Some(State::Loaded(_))) {
            self.settle();
        }
    }
}

/// A hash of the settings saved for each domain and of how it is listed, to tell which domains a change has affected: a shared token is part of
/// the settings of every domain that uses it. The hash has a random key and stays in memory; no token is kept.
pub struct Stamps {
    key: RandomState,
    seen: HashMap<Site, u64>,
}

impl Stamps {
    pub fn new(home: &Home) -> Stamps {
        let mut stamps = Stamps { key: RandomState::new(), seen: HashMap::new() };
        stamps.renew(home);
        stamps
    }

    /// The domains whose settings are not what they were the last time, with those that came and went.
    pub fn renew(&mut self, home: &Home) -> HashSet<Site> {
        let own = home.own_site_if_any(); // listed below too, unless it has no domain yet
        let mut now = HashMap::from([(own.clone(), self.stamp(&own, None))]);
        now.extend(home.entries().unwrap_or_default().iter().map(|entry| {
            let site = Site::from(entry);
            let stamp = self.stamp(&site, Some(entry));
            (site, stamp)
        }));
        let before = std::mem::replace(&mut self.seen, now);
        let sites = before.keys().chain(self.seen.keys());
        sites.filter(|site| before.get(site) != self.seen.get(site)).cloned().collect()
    }

    fn stamp(&self, site: &Site, entry: Option<&Entry>) -> u64 {
        let listed = entry.map(|entry| {
            let problem = entry.problem.as_ref().map(|problem| sentence_for(entry, problem));
            (entry.state.as_str(), entry.default, problem)
        });
        match site.config() {
            Ok(config) => self.key.hash_one((KEYS.map(|key| config.get(key)), listed)),
            Err(error) => self.key.hash_one((describe(&error), listed)),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The screen that shows `entries` once each has been read, one after the other.
    pub fn read_all<T: Part>(
        entries: Result<Vec<Entry>>,
        read: impl Fn(&Entry) -> T,
    ) -> std::result::Result<T::Screen, String> {
        let entries = entries.map_err(|error| describe(&error))?;
        let parts: Vec<(Site, T)> = entries.iter().map(|entry| (entry.into(), read(entry))).collect();
        match T::join(&parts.iter().map(|(site, part)| (site, Some(part))).collect::<Vec<_>>()) {
            State::Loaded(screen) => Ok(screen),
            State::Failed(error) => Err(error),
            State::Loading => panic!("a domain was not read"),
        }
    }
}
