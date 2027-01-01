//! A player put right by the server is eased there, and never from further off than they could
//! have gone themselves: a game that says nothing of jumps (`me_jumped`) still has a respawn
//! drawn at once, not as a slide across the map.

mod rig;

use netkit_room::Room;
use netkit_sim::{Events, Game, View, record};
use rig::{Rig, Shape};

record! { struct Go { x: range(-1.0, 1.0, 8) } }
record! { struct Hop { far: range(-400.0, 400.0, 16) } }
record! { struct At { x: float } }
record! { struct Nil { x: bits(1) } }

/// Walkers on a line, 6 units a second, whom the server puts `far` further along when they ask:
/// nothing their page foresees. It has no `me_jumped`.
struct Hopper([At; 2]);

const WALK: f32 = 6.0;

impl Game for Hopper {
    const NAME: &'static str = "hopper";
    const SEATS: usize = 2;
    const MAX_ENTITIES: usize = 2;
    type Input = Go;
    type Act = Hop;
    type Me = At;
    type Entity = Nil;
    type Event = ();

    fn new(_: u64) -> Self {
        Hopper([At::default(); 2])
    }
    fn act(&mut self, seat: usize, a: &Hop, _: &mut Events<()>) {
        self.0[seat].x += a.far;
    }
    fn step(&mut self, inputs: &[Go], _: &mut Events<()>) {
        self.0.iter_mut().zip(inputs).for_each(|(me, i)| Self::predict(me, i));
    }
    fn view(&self, _: usize, _: &mut View<'_, Nil>) {}
    fn me(&self, seat: usize) -> At {
        self.0[seat]
    }
    fn predict(me: &mut At, i: &Go) {
        me.x += i.x * WALK / Self::TICK_HZ as f32;
    }
    fn hash(&self) -> u64 {
        0
    }
}

/// A player walks for three seconds, then is put `far` along `times` times, a tenth of a second
/// apart. The furthest they were then drawn from where their page has them, and the most they
/// were drawn to move in one frame.
fn hopped(shape: Shape, far: f32, times: u32) -> (f32, f32) {
    let mut rig = Rig::new(Room::<Hopper>::new(1, false), 4);
    rig.held = Box::new(|_, _| Go { x: 1.0 });
    let p = rig.join(shape);
    rig.ticks(90);
    let (mut off, mut moved, mut last) = (0.0f32, 0.0f32, None::<f32>);
    for t in 0..120 {
        let mut hop = t % 3 == 0 && t / 3 < times;
        rig.tick_with(|rig, k| {
            let c = &mut rig.pages[k].client;
            if std::mem::take(&mut hop) {
                assert!(c.act(Hop { far }));
            }
            let (drawn, has) = (c.me(rig.now).unwrap().x, c.me_now().unwrap().x);
            off = off.max((drawn - has).abs());
            moved = moved.max(last.map_or(0.0, |l| (drawn - l).abs()));
            last = Some(drawn);
        });
    }
    let (s, c) = (rig.room.stats(), &rig.pages[p].client);
    assert_eq!((s.malformed, c.acts_waiting()), (0, 0));
    // Wherever they were drawn meanwhile, they end where the server has them.
    let (drawn, is) = (c.me(rig.now).unwrap().x, rig.room.game().0[rig.pages[p].seat].x);
    assert!((drawn - is).abs() < 3.0 * WALK, "{drawn} {is}");
    (off, moved)
}

const STEADY: Shape = Shape::clean(50.0);
/// 300 ms there and back, uneven, three in a hundred lost.
const BAD: Shape = Shape::lossy(150.0, 25.0, 0.03);

#[test]
fn a_respawn_is_drawn_at_once_in_a_game_that_never_said_what_a_jump_is() {
    for shape in [STEADY, BAD] {
        let (off, moved) = hopped(shape, 300.0, 1);
        println!("put 300 along: drawn at most {off:.2} from where the page has them, {moved:.1} in a frame");
        // Never drawn further from where they are than a second of their own walking. (It was
        // most of the 300, eased away over a quarter of a second: a slide across the map.)
        assert!(off <= WALK + 1.0, "{off}");
        assert!(moved > 250.0, "there in one frame: {moved}");
    }
}

#[test]
fn corrections_do_not_pile_up_past_a_second_of_walking() {
    // Five and a half along, ten times a second: each is less than a second's walk, and eased.
    for shape in [STEADY, BAD] {
        let (off, moved) = hopped(shape, 5.5, 30);
        println!(
            "put 5.5 along 30 times: drawn at most {off:.2} from where the page has them, {moved:.2} in a frame"
        );
        assert!(off <= WALK + 1.0, "{off}");
    }
}

/// The twin: what is less than that is eased as it ever was, on a good line and a bad one. The
/// cap takes nothing from a player who is only mispredicted a little.
#[test]
fn a_small_correction_is_still_eased_on_any_line() {
    for shape in [STEADY, BAD] {
        let (off, moved) = hopped(shape, 2.0, 1);
        println!("put 2 along: drawn at most {off:.2} from where the page has them, {moved:.2} in a frame");
        // Not there at once: the two units are covered over some frames.
        assert!(off > 1.0 && moved < 1.0, "{off} {moved}");
    }
}
