const ADMIN: &str = "admin";
const MODERATOR: &str = "moderator";

pub const DESCRIPTIONS: [[&str; 2]; 2] = [
    [ADMIN, "can perform every moderation action in the group"],
    [
        MODERATOR,
        "can delete events, update the pin list and remove members who have no role",
    ],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    pub roles: Roles,
    pub since: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Roles {
    pub is_admin: bool,
    pub is_moderator: bool,
}

impl Roles {
    pub const ADMIN: Self = Self {
        is_admin: true,
        is_moderator: false,
    };

    pub fn from_names(names: &[String]) -> Self {
        let includes = |role: &str| names.iter().any(|name| name == role);
        Self {
            is_admin: includes(ADMIN),
            is_moderator: includes(MODERATOR),
        }
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        let held = [(self.is_admin, ADMIN), (self.is_moderator, MODERATOR)];
        held.into_iter()
            .filter_map(|(is_held, name)| is_held.then_some(name))
    }

    pub fn is_empty(self) -> bool {
        !self.is_admin && !self.is_moderator
    }

    pub fn can_moderate(self) -> bool {
        !self.is_empty()
    }
}
