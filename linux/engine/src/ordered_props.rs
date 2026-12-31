//! `org.freedesktop.DBus.Properties` in the order of arrival (docs/spec/linux.md §2). ibus-daemon writes `ContentType` through this
//! interface without waiting for the answer and sends the next key right behind it. An interface with `spawn = false` runs its calls inside
//! zbus's dispatch loop, one after another; the `Properties` that zbus puts on every object has no such setting and runs each call as a task
//! of its own, so the keys behind a write would run before it: in a password field they would reach the engine.
//!
//! So an object whose interface has `spawn = false` is served with [`serve_ordered`], never with `ObjectServer::at` alone. In the library
//! because the binary has no tests of its own (Cargo.toml).

use std::collections::HashMap;
use std::marker::PhantomData;
use zbus::message::Header;
use zbus::names::InterfaceName;
use zbus::object_server::{Interface, InterfaceRef, SignalEmitter};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{fdo, interface, Connection, ObjectServer};

/// The properties of the interface `I` on the same object, answered like zbus's own `Properties` does, but inside the dispatch loop. It knows
/// `I` only: any other interface name is `UnknownInterface` (zbus's own answers `GetAll` of an interface without properties with an empty map).
pub struct OrderedProperties<I>(PhantomData<fn() -> I>);

/// The interface `I` of the object the call is for.
async fn target<I: Interface>(server: &ObjectServer, header: &Header<'_>, name: &InterfaceName<'_>) -> fdo::Result<InterfaceRef<I>> {
    let unknown = || fdo::Error::UnknownInterface(format!("Unknown interface '{name}'"));
    if *name != I::name() {
        return Err(unknown());
    }
    let path = header.path().ok_or(zbus::Error::MissingField)?;
    server.interface::<_, I>(path).await.map_err(|_| unknown())
}

fn unknown_property(name: &str) -> fdo::Error {
    fdo::Error::UnknownProperty(format!("Unknown property '{name}'"))
}

#[interface(name = "org.freedesktop.DBus.Properties", spawn = false, introspection_docs = false)]
impl<I: Interface> OrderedProperties<I> {
    async fn get(
        &self,
        interface_name: InterfaceName<'_>,
        property_name: &str,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] em: SignalEmitter<'_>,
    ) -> fdo::Result<OwnedValue> {
        let r = target::<I>(server, &header, &interface_name).await?;
        let g = r.get().await;
        Interface::get(&*g, property_name, server, conn, Some(&header), &em).await.unwrap_or_else(|| Err(unknown_property(property_name)))
    }

    async fn get_all(
        &self,
        interface_name: InterfaceName<'_>,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] em: SignalEmitter<'_>,
    ) -> fdo::Result<HashMap<String, OwnedValue>> {
        let r = target::<I>(server, &header, &interface_name).await?;
        let g = r.get().await;
        Interface::get_all(&*g, server, conn, Some(&header), &em).await
    }

    /// The write is done, and `PropertiesChanged` sent, when this returns; the next call to the object starts after that. Only `&mut self`
    /// setters are reached (`Interface::set_mut`); a property with a `&self` setter would be answered `UnknownProperty`.
    #[allow(clippy::too_many_arguments)]
    async fn set(
        &self,
        interface_name: InterfaceName<'_>,
        property_name: &str,
        value: Value<'_>,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] em: SignalEmitter<'_>,
    ) -> fdo::Result<()> {
        let r = target::<I>(server, &header, &interface_name).await?;
        let mut g = r.get_mut().await;
        Interface::set_mut(&mut *g, property_name, &value, server, conn, Some(&header), &em)
            .await
            .unwrap_or_else(|| Err(unknown_property(property_name)))
    }
}

/// Serves `iface` at `path` (an object that is not served yet) with [`OrderedProperties`] in the place of zbus's own `Properties`. An error at
/// any step is returned and `iface` is taken off again: it is never left with the properties that let a key pass.
pub async fn serve_ordered<I: Interface>(server: &ObjectServer, path: &OwnedObjectPath, iface: I) -> zbus::Result<()> {
    if !server.at(path, iface).await? {
        return Err(zbus::Error::InterfaceExists(I::name(), path.clone().into_inner()));
    }
    let replaced = replace_properties::<I>(server, path).await;
    if replaced.is_err() {
        let _ = server.remove::<I, _>(path).await;
    }
    replaced
}

async fn replace_properties<I: Interface>(server: &ObjectServer, path: &OwnedObjectPath) -> zbus::Result<()> {
    server.remove::<fdo::Properties, _>(path).await?;
    if !server.at(path, OrderedProperties::<I>(PhantomData)).await? {
        return Err(zbus::Error::InterfaceExists(OrderedProperties::<I>::name(), path.clone().into_inner()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use zbus::blocking::{connection::Builder, Connection as Client, MessageIterator};
    use zbus::message::{Message, Type};
    use zbus::zvariant::DynamicType;

    const ENGINE: &str = "org.example.Engine";
    const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
    const NORMAL: (u32, u32) = (0, 0);
    const PASSWORD: (u32, u32) = (8, 0);

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Ran {
        /// A key, and the field type it ran under.
        Key(u32, (u32, u32)),
        Set((u32, u32)),
    }
    type Log = Arc<Mutex<Vec<Ran>>>;

    /// A stand-in for the engine object: the same `spawn = false`, the same kind of property.
    struct Toy {
        content_type: (u32, u32),
        log: Log,
    }

    #[interface(name = "org.example.Engine", spawn = false)]
    impl Toy {
        async fn key(&mut self, n: u32) {
            self.log.lock().unwrap().push(Ran::Key(n, self.content_type));
        }
        #[zbus(property)]
        fn content_type(&self) -> (u32, u32) {
            self.content_type
        }
        #[zbus(property)]
        async fn set_content_type(&mut self, v: (u32, u32)) {
            self.content_type = v;
            self.log.lock().unwrap().push(Ran::Set(v));
        }
        #[zbus(property)]
        fn focus_id(&self) -> bool {
            false
        }
    }

    /// Served while the connection is built, like the Factory: a call sent before zbus's dispatch loop runs would be lost.
    struct Root;
    #[interface(name = "org.example.Root")]
    impl Root {}

    struct Peers {
        server: Client,
        client: Client,
        path: OwnedObjectPath,
        log: Log,
    }

    /// Two ends of one socket: the toy engine on one, served in order or with zbus's own `Properties`, and the caller on the other.
    fn peers(ordered: bool) -> Peers {
        let (a, b) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            Builder::async_io_unix_stream(a).server(zbus::Guid::generate()).unwrap().p2p().serve_at("/", Root).unwrap().build().unwrap()
        });
        let client = Builder::async_io_unix_stream(b).p2p().method_timeout(Duration::from_secs(10)).build().unwrap();
        let server = server.join().unwrap();
        let path = OwnedObjectPath::try_from("/engine/1").unwrap();
        let log = Log::default();
        let toy = Toy { content_type: NORMAL, log: log.clone() };
        let objects = server.object_server().inner().clone();
        zbus::block_on(async {
            if ordered {
                serve_ordered(&objects, &path, toy).await.unwrap();
            } else {
                assert!(objects.at(&path, toy).await.unwrap());
            }
        });
        Peers { server, client, path, log }
    }

    impl Peers {
        /// Sends a call and does not wait for its answer, as ibus-daemon does.
        fn send<B: zbus::export::serde::Serialize + DynamicType>(&self, iface: &str, method: &str, body: &B) -> Message {
            let m = Message::method_call(&self.path, method).unwrap().interface(iface).unwrap().build(body).unwrap();
            self.client.send(&m).unwrap();
            m
        }
        fn key(&self, n: u32) {
            self.send(ENGINE, "Key", &(n,));
        }
        fn set(&self, v: (u32, u32)) -> Message {
            self.send(PROPERTIES, "Set", &(ENGINE, "ContentType", Value::from(v)))
        }
        fn call<B: zbus::export::serde::Serialize + DynamicType>(&self, method: &str, body: &B) -> zbus::Result<Message> {
            self.client.call_method(None::<&str>, &self.path, Some(PROPERTIES), method, body)
        }
        /// What ran, once `n` calls did. Fails if progress stalls for 10 s or total runtime exceeds 120 s,
        /// so a slow CI runner making steady progress does not flake while a real deadlock still fails fast.
        fn ran(&self, n: usize) -> Vec<Ran> {
            let start = Instant::now();
            wait_for_progress(
                n,
                Duration::from_secs(10),
                Duration::from_secs(120),
                || start.elapsed(),
                || std::thread::sleep(Duration::from_millis(1)),
                || self.log.lock().unwrap().len(),
            )
            .unwrap_or_else(|msg| panic!("{msg}"));
            self.log.lock().unwrap().clone()
        }
        /// One round of a visit to a password field, sent without waiting for any answer.
        fn password_visit(&self) -> Vec<Ran> {
            self.log.lock().unwrap().clear();
            self.key(1);
            self.set(PASSWORD);
            self.key(2);
            self.key(3);
            self.set(NORMAL);
            self.key(4);
            self.ran(6)
        }
    }

    fn wait_for_progress(
        target: usize,
        stall_limit: Duration,
        total_limit: Duration,
        mut elapsed: impl FnMut() -> Duration,
        mut pause: impl FnMut(),
        mut count: impl FnMut() -> usize,
    ) -> Result<(), String> {
        let mut last_progress = elapsed();
        let mut seen = count();
        while seen < target {
            let now = elapsed();
            let stalled = now.saturating_sub(last_progress);
            if stalled >= stall_limit {
                return Err(format!(
                    "stalled at {seen} of {target} calls for {:.1}s (total {:.1}s)",
                    stalled.as_secs_f64(),
                    now.as_secs_f64(),
                ));
            }
            if now >= total_limit {
                return Err(format!("only {seen} of {target} calls ran in {:.1}s", now.as_secs_f64()));
            }
            pause();
            let next = count();
            if next > seen {
                seen = next;
                last_progress = elapsed();
            }
        }
        Ok(())
    }

    #[test]
    fn wait_for_progress_allows_slow_progress_and_catches_stalls_and_cap() {
        use std::cell::Cell;

        // Steady progress: 1 call every 5 s beats a 10 s stall limit even when total (25 s) exceeds 10 s.
        let clock = Cell::new(Duration::ZERO);
        wait_for_progress(
            5,
            Duration::from_secs(10),
            Duration::from_secs(120),
            || clock.get(),
            || clock.set(clock.get() + Duration::from_secs(5)),
            || (clock.get().as_secs() / 5) as usize,
        )
        .unwrap();

        // Stalled: stops advancing after 1 call -> fails at stall_limit rather than waiting for total_limit.
        let clock = Cell::new(Duration::ZERO);
        let err = wait_for_progress(
            5,
            Duration::from_secs(10),
            Duration::from_secs(120),
            || clock.get(),
            || clock.set(clock.get() + Duration::from_secs(1)),
            || 1,
        )
        .unwrap_err();
        assert!(err.contains("stalled at 1 of 5"), "{err}");
        assert_eq!(clock.get(), Duration::from_secs(10));

        // Total cap: keeps advancing every 5 s (never stalls) but exceeds total_limit before reaching target.
        let clock = Cell::new(Duration::ZERO);
        let err = wait_for_progress(
            100,
            Duration::from_secs(10),
            Duration::from_secs(120),
            || clock.get(),
            || clock.set(clock.get() + Duration::from_secs(5)),
            || (clock.get().as_secs() / 5) as usize,
        )
        .unwrap_err();
        assert!(err.contains("only 24 of 100 calls ran"), "{err}");
        assert_eq!(clock.get(), Duration::from_secs(120));
    }

    const IN_ORDER: [Ran; 6] =
        [Ran::Key(1, NORMAL), Ran::Set(PASSWORD), Ran::Key(2, PASSWORD), Ran::Key(3, PASSWORD), Ran::Set(NORMAL), Ran::Key(4, NORMAL)];

    #[test]
    fn a_property_write_keeps_its_place_among_calls() {
        let p = peers(true);
        for round in 0..200 {
            assert_eq!(p.password_visit(), IN_ORDER, "round {round}");
        }
    }

    /// Another thread takes and drops the engine's lock all the time, as the timer, the replay and the settings reload do.
    #[test]
    fn the_order_holds_while_another_thread_takes_the_lock() {
        const KEYS: u32 = 500;
        let p = peers(true);
        let (stop, taken) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(0u32)));
        let other = {
            let (server, path, stop, taken) = (p.server.object_server().inner().clone(), p.path.clone(), stop.clone(), taken.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    zbus::block_on(async {
                        let r = server.interface::<_, Toy>(&path).await.unwrap();
                        let _g = r.get_mut().await;
                        *taken.lock().unwrap() += 1;
                        std::thread::sleep(Duration::from_micros(200));
                    });
                }
            })
        };
        while *taken.lock().unwrap() == 0 {
            std::thread::yield_now();
        }
        // Every tenth key is followed by a write, so both kinds of call wait for the lock.
        let (mut expected, mut now) = (Vec::new(), NORMAL);
        for n in 0..KEYS {
            p.key(n);
            expected.push(Ran::Key(n, now));
            if n % 10 == 9 {
                now = (n, 0);
                p.set(now);
                expected.push(Ran::Set(now));
            }
        }
        let ran = p.ran(expected.len());
        stop.store(true, Ordering::Release);
        other.join().unwrap();
        assert!(*taken.lock().unwrap() > 10, "the other thread hardly took the lock: {}", taken.lock().unwrap());
        assert_eq!(ran, expected);
    }

    /// Why `serve_ordered` exists: with zbus's own `Properties` a key passes the write. If this fails after a zbus update, zbus has changed
    /// and this module may no longer be needed.
    #[test]
    fn the_built_in_properties_would_let_a_key_pass() {
        let p = peers(false);
        let passed = (0..200).any(|_| p.password_visit().contains(&Ran::Key(2, NORMAL)));
        assert!(passed, "no key passed a property write in 200 rounds");
    }

    fn told(r: zbus::Result<Message>) -> String {
        match r {
            Ok(m) => format!("{:?}", m.body().deserialize::<zbus::zvariant::Structure<'_>>().unwrap()),
            Err(zbus::Error::MethodError(name, text, _)) => format!("{name}: {text:?}"),
            Err(e) => panic!("no answer from the object: {e}"),
        }
    }

    #[test]
    fn get_get_all_and_errors_answer_as_before() {
        let (new, old) = (peers(true), peers(false));
        for p in [&new, &old] {
            p.call("Set", &(ENGINE, "ContentType", Value::from(PASSWORD))).unwrap();
            let v: OwnedValue = p.call("Get", &(ENGINE, "ContentType")).unwrap().body().deserialize().unwrap();
            assert_eq!(<(u32, u32)>::try_from(v).unwrap(), PASSWORD);
            let all: HashMap<String, OwnedValue> = p.call("GetAll", &(ENGINE,)).unwrap().body().deserialize().unwrap();
            let mut names: Vec<_> = all.keys().map(String::as_str).collect();
            names.sort_unstable();
            assert_eq!(names, ["ContentType", "FocusId"]);
            assert_eq!(<(u32, u32)>::try_from(all["ContentType"].clone()).unwrap(), PASSWORD);
        }
        let v = || Value::from(NORMAL);
        for (what, error, new, old) in [
            ("Get, unknown property", "UnknownProperty", new.call("Get", &(ENGINE, "Nope")), old.call("Get", &(ENGINE, "Nope"))),
            ("Get, unknown interface", "UnknownInterface", new.call("Get", &("org.example.No", "X")), old.call("Get", &("org.example.No", "X"))),
            ("GetAll, unknown interface", "UnknownInterface", new.call("GetAll", &("org.example.No",)), old.call("GetAll", &("org.example.No",))),
            ("Set, unknown property", "UnknownProperty", new.call("Set", &(ENGINE, "Nope", v())), old.call("Set", &(ENGINE, "Nope", v()))),
            ("Set, unknown interface", "UnknownInterface", new.call("Set", &("org.example.No", "X", v())), old.call("Set", &("org.example.No", "X", v()))),
            ("Set, wrong type", "", new.call("Set", &(ENGINE, "ContentType", Value::from("8"))), old.call("Set", &(ENGINE, "ContentType", Value::from("8")))),
            ("Set, read-only property", "", new.call("Set", &(ENGINE, "FocusId", Value::from(true))), old.call("Set", &(ENGINE, "FocusId", Value::from(true)))),
        ] {
            assert!(new.is_err(), "{what}");
            let new = told(new);
            assert_eq!(new, told(old), "{what}");
            assert!(new.contains(error), "{what}: {new}");
        }
        // None of the refused writes changed anything.
        let after: OwnedValue = new.call("Get", &(ENGINE, "ContentType")).unwrap().body().deserialize().unwrap();
        assert_eq!(<(u32, u32)>::try_from(after).unwrap(), PASSWORD);
    }

    #[test]
    fn a_write_still_announces_the_change() {
        let p = peers(true);
        let messages = MessageIterator::from(&p.client);
        let set = p.set(PASSWORD);
        let mut announced = Vec::new();
        // The signal is sent before the answer, so the answer ends the search.
        for m in messages {
            let m = m.unwrap();
            let h = m.header();
            match h.message_type() {
                Type::Signal if h.member().is_some_and(|n| n.as_str() == "PropertiesChanged") => {
                    assert_eq!(h.path().unwrap().as_str(), p.path.as_str());
                    assert_eq!(h.interface().unwrap().as_str(), PROPERTIES);
                    let (iface, changed, gone): (String, HashMap<String, OwnedValue>, Vec<String>) = m.body().deserialize().unwrap();
                    assert_eq!((iface.as_str(), changed.len(), gone.len()), (ENGINE, 1, 0));
                    announced.push(<(u32, u32)>::try_from(changed["ContentType"].clone()).unwrap());
                }
                Type::MethodReturn if h.reply_serial() == Some(set.header().primary().serial_num()) => break,
                Type::Error => panic!("the write failed: {m:?}"),
                _ => {}
            }
        }
        assert_eq!(announced, [PASSWORD]);
    }

    #[test]
    fn removing_the_engine_removes_the_object() {
        let p = peers(true);
        p.call("Get", &(ENGINE, "ContentType")).unwrap();
        let objects = p.server.object_server().inner().clone();
        // The path is taken: refused, and what is served there stays.
        let again = zbus::block_on(serve_ordered(&objects, &p.path, Toy { content_type: NORMAL, log: Log::default() }));
        assert!(matches!(again, Err(zbus::Error::InterfaceExists(..))), "{again:?}");
        assert_eq!(p.password_visit(), IN_ORDER);
        // `true`: nothing but the standard interfaces was left, so the object is gone.
        assert!(zbus::block_on(objects.remove::<Toy, _>(&p.path)).unwrap());
        for r in [
            p.call("Get", &(ENGINE, "ContentType")),
            p.client.call_method(None::<&str>, &p.path, Some(ENGINE), "Key", &(1u32,)),
        ] {
            assert!(r.is_err());
            let e = told(r);
            assert!(e.contains("UnknownObject"), "{e}");
        }
        // The path can be served again, in order.
        zbus::block_on(serve_ordered(&objects, &p.path, Toy { content_type: NORMAL, log: p.log.clone() })).unwrap();
        assert_eq!(p.password_visit(), IN_ORDER);
    }
}
