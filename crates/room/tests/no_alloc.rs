//! A room allocates nothing after it is made: a step is the same work every time, and a server full
//! of them never waits on the heap.

use netkit_alloc::{CountingAlloc, count};
use netkit_client::Client;
use netkit_room::Room;
use netkit_room::toy::{Pick, Toy, wander};

#[global_allocator]
static A: CountingAlloc = CountingAlloc;

#[test]
fn a_step_and_its_datagrams_allocate_nothing() {
    let mut room = Room::<Toy>::new(3, true);
    let seats: Vec<usize> = (0..6).map(|_| room.join().unwrap()).collect();
    let mut clients: Vec<Client<Toy>> = seats.iter().map(|_| Client::new()).collect();
    let mut mail = [(0usize, [0u8; 1200], 0usize); 32];
    let mut now = 1.0;
    for n in 0..900 {
        let mut k = 0;
        let ((), heap) = count(|| {
            room.step();
            room.send((now * 1e6) as u64, &mut |s, b| {
                mail[k].0 = s;
                mail[k].1[..b.len()].copy_from_slice(b);
                mail[k].2 = b.len();
                k += 1;
            });
        });
        assert_eq!(heap, 0, "tick {n}");
        now += 1.0 / 30.0;
        for (seat, b, len) in &mail[..k] {
            let c = &mut clients[seats.iter().position(|s| s == seat).unwrap()];
            c.receive(&b[..*len], now).unwrap();
        }
        for (seat, c) in seats.iter().zip(&mut clients) {
            if n % 30 == 7 {
                c.act(Pick { what: n });
            }
            let held = wander(n, *seat);
            let mut buf = [0; 1200];
            if c.update(now, held) {
                let len = c.packet(now, &mut buf).unwrap();
                let (r, heap) = count(|| room.receive(*seat, &buf[..len], (now * 1e6) as u64));
                r.unwrap();
                assert_eq!(heap, 0);
            }
        }
    }
    assert!(room.game().picks > 100);
}
