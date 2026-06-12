use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;
use std::mem;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    epoch: u64,
    index: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WritError {
    StaleMark,
    MarkPastEnd,
}

trait Undo<Root> {
    fn undo(self: Box<Self>, root: &mut Root);
}

pub struct Writ<Root> {
    root: Root,
    journal: Vec<Box<dyn Undo<Root>>>,
    epoch: u64,
}

impl<Root> Writ<Root> {
    pub fn new(root: Root) -> Self {
        Self {
            root,
            journal: Vec::new(),
            epoch: 0,
        }
    }

    pub fn get(&self) -> &Root {
        &self.root
    }

    pub fn into_inner(self) -> Root {
        self.root
    }

    pub fn mark(&self) -> Mark {
        Mark {
            epoch: self.epoch,
            index: self.journal.len(),
        }
    }

    pub fn pending_ops(&self) -> usize {
        self.journal.len()
    }

    pub fn commit(&mut self) {
        self.journal.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub fn rollback(&mut self, mark: Mark) -> Result<(), WritError> {
        if mark.epoch != self.epoch {
            return Err(WritError::StaleMark);
        }

        if mark.index > self.journal.len() {
            return Err(WritError::MarkPastEnd);
        }

        while self.journal.len() > mark.index {
            let op = self.journal.pop().expect("journal length checked");
            op.undo(&mut self.root);
        }

        Ok(())
    }

    pub fn edit<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        f(self)
    }

    pub fn speculate<R, E>(&mut self, f: impl FnOnce(&mut Self) -> Result<R, E>) -> Result<R, E> {
        let mark = self.mark();

        match f(self) {
            Ok(value) => Ok(value),
            Err(err) => {
                let _ = self.rollback(mark);
                Err(err)
            }
        }
    }

    pub fn set_cell<Value, Accessor>(&mut self, accessor: Accessor, new_value: Value)
    where
        Value: 'static,
        Accessor: Fn(&mut Root) -> &mut TrackedCell<Value> + 'static,
    {
        let old_value = {
            let cell = accessor(&mut self.root);
            mem::replace(&mut cell.value, new_value)
        };

        self.journal.push(Box::new(CellSetOp {
            accessor,
            old_value,
        }));
    }

    pub fn vec_push<Value, Accessor>(&mut self, accessor: Accessor, value: Value)
    where
        Value: 'static,
        Accessor: Fn(&mut Root) -> &mut TrackedVec<Value> + 'static,
    {
        let len_before = {
            let vec = accessor(&mut self.root);
            let len_before = vec.items.len();
            vec.items.push(value);
            len_before
        };

        self.journal.push(Box::new(VecPushOp {
            accessor,
            len_before,
            _value: PhantomData,
        }));
    }

    pub fn vec_pop<Value, Accessor>(&mut self, accessor: Accessor) -> Option<Value>
    where
        Value: Clone + 'static,
        Accessor: Fn(&mut Root) -> &mut TrackedVec<Value> + 'static,
    {
        let popped = {
            let vec = accessor(&mut self.root);
            vec.items.pop()
        };

        if let Some(value) = popped.as_ref() {
            self.journal.push(Box::new(VecPopOp {
                accessor,
                value: value.clone(),
            }));
        }

        popped
    }

    pub fn vec_set<Value, Accessor>(&mut self, accessor: Accessor, index: usize, new_value: Value)
    where
        Value: 'static,
        Accessor: Fn(&mut Root) -> &mut TrackedVec<Value> + 'static,
    {
        let old_value = {
            let vec = accessor(&mut self.root);
            assert!(index < vec.items.len(), "vec_set index out of bounds");
            mem::replace(&mut vec.items[index], new_value)
        };

        self.journal.push(Box::new(VecSetOp {
            accessor,
            index,
            old_value,
        }));
    }

    pub fn map_insert<Key, Value, Accessor>(&mut self, accessor: Accessor, key: Key, value: Value)
    where
        Key: Eq + Hash + Clone + 'static,
        Value: 'static,
        Accessor: Fn(&mut Root) -> &mut TrackedMap<Key, Value> + 'static,
    {
        let old_value = {
            let map = accessor(&mut self.root);
            map.items.insert(key.clone(), value)
        };

        self.journal.push(Box::new(MapInsertOp {
            accessor,
            key,
            old_value,
        }));
    }

    pub fn map_remove<Key, Value, Accessor>(&mut self, accessor: Accessor, key: &Key) -> bool
    where
        Key: Eq + Hash + Clone + 'static,
        Value: 'static,
        Accessor: Fn(&mut Root) -> &mut TrackedMap<Key, Value> + 'static,
    {
        let removed = {
            let map = accessor(&mut self.root);
            map.items.remove_entry(key)
        };

        if let Some((key, value)) = removed {
            self.journal.push(Box::new(MapRemoveOp {
                accessor,
                key,
                value,
            }));
            true
        } else {
            false
        }
    }
}

struct CellSetOp<Accessor, Value> {
    accessor: Accessor,
    old_value: Value,
}

impl<Root, Value, Accessor> Undo<Root> for CellSetOp<Accessor, Value>
where
    Value: 'static,
    Accessor: Fn(&mut Root) -> &mut TrackedCell<Value> + 'static,
{
    fn undo(self: Box<Self>, root: &mut Root) {
        let cell = (self.accessor)(root);
        cell.value = self.old_value;
    }
}

struct VecPushOp<Accessor, Value> {
    accessor: Accessor,
    len_before: usize,
    _value: PhantomData<fn() -> Value>,
}

impl<Root, Value, Accessor> Undo<Root> for VecPushOp<Accessor, Value>
where
    Value: 'static,
    Accessor: Fn(&mut Root) -> &mut TrackedVec<Value> + 'static,
{
    fn undo(self: Box<Self>, root: &mut Root) {
        let vec = (self.accessor)(root);
        vec.items.truncate(self.len_before);
    }
}

struct VecPopOp<Accessor, Value> {
    accessor: Accessor,
    value: Value,
}

impl<Root, Value, Accessor> Undo<Root> for VecPopOp<Accessor, Value>
where
    Value: 'static,
    Accessor: Fn(&mut Root) -> &mut TrackedVec<Value> + 'static,
{
    fn undo(self: Box<Self>, root: &mut Root) {
        let vec = (self.accessor)(root);
        vec.items.push(self.value);
    }
}

struct VecSetOp<Accessor, Value> {
    accessor: Accessor,
    index: usize,
    old_value: Value,
}

impl<Root, Value, Accessor> Undo<Root> for VecSetOp<Accessor, Value>
where
    Value: 'static,
    Accessor: Fn(&mut Root) -> &mut TrackedVec<Value> + 'static,
{
    fn undo(self: Box<Self>, root: &mut Root) {
        let vec = (self.accessor)(root);
        vec.items[self.index] = self.old_value;
    }
}

struct MapInsertOp<Accessor, Key, Value> {
    accessor: Accessor,
    key: Key,
    old_value: Option<Value>,
}

impl<Root, Key, Value, Accessor> Undo<Root> for MapInsertOp<Accessor, Key, Value>
where
    Key: Eq + Hash + 'static,
    Value: 'static,
    Accessor: Fn(&mut Root) -> &mut TrackedMap<Key, Value> + 'static,
{
    fn undo(self: Box<Self>, root: &mut Root) {
        let map = (self.accessor)(root);

        match self.old_value {
            Some(old_value) => {
                map.items.insert(self.key, old_value);
            }
            None => {
                map.items.remove(&self.key);
            }
        }
    }
}

struct MapRemoveOp<Accessor, Key, Value> {
    accessor: Accessor,
    key: Key,
    value: Value,
}

impl<Root, Key, Value, Accessor> Undo<Root> for MapRemoveOp<Accessor, Key, Value>
where
    Key: Eq + Hash + 'static,
    Value: 'static,
    Accessor: Fn(&mut Root) -> &mut TrackedMap<Key, Value> + 'static,
{
    fn undo(self: Box<Self>, root: &mut Root) {
        let map = (self.accessor)(root);
        map.items.insert(self.key, self.value);
    }
}

pub struct TrackedCell<T> {
    value: T,
}

impl<T> TrackedCell<T> {
    pub fn new(value: T) -> Self {
        Self { value }
    }

    pub fn get(&self) -> &T {
        &self.value
    }
}

impl<T: fmt::Debug> fmt::Debug for TrackedCell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}

pub struct TrackedVec<T> {
    items: Vec<T>,
}

impl<T> TrackedVec<T> {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn from_vec(items: Vec<T>) -> Self {
        Self { items }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.items.get(index)
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter()
    }
}

impl<T> Default for TrackedVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: fmt::Debug> fmt::Debug for TrackedVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.items.fmt(f)
    }
}

pub struct TrackedMap<K, V> {
    items: HashMap<K, V>,
}

impl<K, V> TrackedMap<K, V>
where
    K: Eq + Hash,
{
    pub fn new() -> Self {
        Self {
            items: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        self.items.get(key)
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.items.contains_key(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.items.iter()
    }
}

impl<K, V> Default for TrackedMap<K, V>
where
    K: Eq + Hash,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> fmt::Debug for TrackedMap<K, V>
where
    K: fmt::Debug + Eq + Hash,
    V: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.items.fmt(f)
    }
}

#[derive(Debug)]
struct Player {
    name: String,
    hp: i32,
}

#[derive(Debug)]
struct World {
    tick: TrackedCell<u64>,
    events: TrackedVec<String>,
    players: TrackedMap<String, Player>,
}

impl World {
    fn new() -> Self {
        Self {
            tick: TrackedCell::new(0),
            events: TrackedVec::new(),
            players: TrackedMap::new(),
        }
    }
}

fn main() {
    let mut world = Writ::new(World::new());

    println!("initial:\n{:#?}\n", world.get());

    let start = world.mark();

    world.edit(|w| {
        w.set_cell(|world| &mut world.tick, 1);

        w.vec_push(
            |world| &mut world.events,
            "spawn Ada".to_string(),
        );

        w.map_insert(
            |world| &mut world.players,
            "ada".to_string(),
            Player {
                name: "Ada".to_string(),
                hp: 100,
            },
        );
    });

    println!(
        "after spawn, pending ops = {}:\n{:#?}\n",
        world.pending_ops(),
        world.get()
    );

    let after_spawn = world.mark();

    world.edit(|w| {
        w.set_cell(|world| &mut world.tick, 2);

        w.vec_push(
            |world| &mut world.events,
            "Ada takes damage".to_string(),
        );

        let key = "ada".to_string();

        let name = w
            .get()
            .players
            .get(&key)
            .map(|player| player.name.clone())
            .unwrap_or_else(|| "Ada".to_string());

        w.map_insert(
            |world| &mut world.players,
            key,
            Player { name, hp: 75 },
        );
    });

    println!("after damage:\n{:#?}\n", world.get());

    let failed_trade: Result<(), &str> = world.speculate(|w| {
        w.vec_push(
            |world| &mut world.events,
            "try impossible trade".to_string(),
        );

        let key = "ada".to_string();
        w.map_remove(|world| &mut world.players, &key);

        Err("trade rejected")
    });

    println!("speculation result: {:?}\n", failed_trade);

    println!(
        "after failed speculation, automatically rolled back:\n{:#?}\n",
        world.get()
    );

    world.rollback(after_spawn).unwrap();

    println!(
        "after rollback to after_spawn mark:\n{:#?}\n",
        world.get()
    );

    world.rollback(start).unwrap();

    println!(
        "after rollback to start mark:\n{:#?}\n",
        world.get()
    );

    world.edit(|w| {
        w.set_cell(|world| &mut world.tick, 99);

        w.vec_push(
            |world| &mut world.events,
            "final committed edit".to_string(),
        );
    });

    world.commit();

    println!(
        "after commit, pending ops = {}:\n{:#?}",
        world.pending_ops(),
        world.get()
    );
}