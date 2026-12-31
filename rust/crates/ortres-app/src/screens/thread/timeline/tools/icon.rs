//! The icons of steps of work (`TimelineToolActivityIcon.tsx`).

use gpui_kit::assets::IconName;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Icon {
    Bot,
    Brain,
    Browser,
    TodoList,
    Alert,
    Computer,
    Code,
    Device,
    Eye,
    Globe,
    Hammer,
    Message,
    Search,
    Edit,
    Terminal,
    PullRequest,
    Ortres,
    Wrench,
    #[default]
    Zap,
}

impl Icon {
    pub fn name(self) -> IconName {
        match self {
            Self::Bot => IconName::Bot,
            Self::Brain => IconName::Brain,
            Self::Browser | Self::Computer => IconName::AppWindow,
            Self::TodoList => IconName::ListTodo,
            Self::Alert => IconName::CircleAlert,
            Self::Code => IconName::CodeXml,
            Self::Device => IconName::Smartphone,
            Self::Eye => IconName::Eye,
            Self::Globe => IconName::Globe,
            Self::Hammer => IconName::Hammer,
            Self::Message => IconName::MessageCircle,
            Self::Search => IconName::Search,
            Self::Edit => IconName::SquarePen,
            Self::Terminal => IconName::Terminal,
            Self::PullRequest => IconName::GitPullRequest,
            Self::Ortres => IconName::MessagesSquare,
            Self::Wrench => IconName::Wrench,
            Self::Zap => IconName::Zap,
        }
    }
}
