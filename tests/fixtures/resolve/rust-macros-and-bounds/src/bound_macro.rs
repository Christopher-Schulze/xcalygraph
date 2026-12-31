macro_rules! mapped {
    ($owner:ident, $slot:pat_param => $value:expr) => {{
        let $slot = $owner.take();
        Some($value)
    }};
}

macro_rules! edited {
    ($owner:ident, mut $slot:ident => { $($step:stmt)* }) => {
        #[allow(redundant_semicolons)]
        {
            let mut $slot = $owner.take();
            $($step)*;
        }
    };
}

struct View { item: Item }
struct Item(u32);
impl Item {
    fn visit(&mut self) -> u32 { self.0 += 1; self.0 } //@item_visit
}

struct Other(u32);
impl Other {
    fn visit(&mut self) -> u32 { self.0 } //@other_visit
}

struct Container { item: Other }
impl Container {
    fn take(&self) -> View { View { item: Item(self.item.0) } }

    fn run(&self, mut this: Container) {
        edited!(self, mut this => {
            this.item.visit(); //= item_visit
        });
        this.item.visit(); //= other_visit
    }

    fn from_input(&self, input: Container) -> Option<u32> {
        mapped!(input, mut row =>
            row.item.visit() //= item_visit
        )
    }

    fn local(&self, mut this: View) -> u32 {
        this.item.visit() //= item_visit
    }
}
