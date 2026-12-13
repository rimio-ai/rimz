use super::oklab::Rgb;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    Claude,
    Money,
}

impl Identity {
    pub(crate) const fn base_rgb(self) -> Rgb {
        match self {
            Self::Claude => (0xd9, 0x77, 0x57),
            Self::Money => (0x85, 0xbb, 0x65),
        }
    }
}
