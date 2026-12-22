//! pt-BR formatting helpers and user-facing messages.

use orbit_security::InviteError;
use orbit_session::{EndReason, RejectReason};

/// "19,6" style decimal (Brazilian comma).
pub fn dec1(v: f32) -> String {
    format!("{v:.1}").replace('.', ",")
}

pub fn mbps(kbps: u32) -> String {
    let m = kbps as f32 / 1000.0;
    if m >= 10.0 { format!("{m:.0} Mbps") } else { format!("{} Mbps", dec1(m)) }
}

/// Expiry label for an invite that ends at `expires_unix` (`u64::MAX`:
/// a fixed room's invite, which never expires).
pub fn invite_expiry(expires_unix: u64, now_unix: u64) -> String {
    if expires_unix == u64::MAX {
        return tr!("convite fixo").into();
    }
    expiry(expires_unix as i64 - now_unix as i64)
}

pub fn expiry(remaining_secs: i64) -> String {
    if remaining_secs <= 0 {
        return tr!("expirado").into();
    }
    let m = (remaining_secs + 59) / 60;
    if m < 60 {
        tr!("expira em {} min", m)
    } else {
        let h = m / 60;
        let r = m % 60;
        if r == 0 { tr!("expira em {} h", h) } else { tr!("expira em {} h {} min", h, r) }
    }
}

pub fn invite_error(e: &InviteError) -> &'static str {
    match e {
        InviteError::Prefix => tr!("Convite inválido. Ele deve começar com orbit://"),
        InviteError::TooLong | InviteError::Encoding | InviteError::Structure | InviteError::Checksum => {
            tr!("O convite está incompleto ou foi copiado errado. Copie-o novamente.")
        }
        InviteError::Version => tr!("Este convite foi criado por uma versão diferente do Orbit."),
        InviteError::Address => tr!("O convite contém um endereço inválido."),
    }
}

/// What an invite says about how the host can be reached.
#[derive(Clone, Copy, Debug, Default)]
pub struct InviteReach {
    /// The host opened the room to the internet (the invite carries more
    /// than the private-network address).
    pub internet: bool,
    /// ...but only through IPv6.
    pub ipv6_only: bool,
}

impl InviteReach {
    pub fn of(invite: &orbit_security::Invite) -> Self {
        let outside = invite.addrs.get(1..).unwrap_or_default();
        Self { internet: !outside.is_empty(), ipv6_only: !outside.is_empty() && outside.iter().all(|a| a.is_ipv6()) }
    }
}

/// Why a join gave up with no answer, told for the kind of invite it was.
fn no_answer(reach: InviteReach) -> &'static str {
    if reach.ipv6_only && orbit_network::internet::route_source_v6().is_none() {
        tr!(
            "Este convite só chega ao anfitrião por IPv6, e a sua internet não tem IPv6. Peça para ele ativar o UPnP no roteador ou usar a VPN, ou crie você a sala com “Criar sala para assistir”."
        )
    } else if reach.internet {
        tr!(
            "O anfitrião não respondeu pela internet: o roteador ou um firewall (do Windows ou do antivírus) do lado dele está barrando a conexão. Peça para ele ver o aviso na sala dele. Pela VPN funciona sempre."
        )
    } else {
        tr!(
            "O anfitrião não respondeu. Peça para ele clicar em “Liberar no Firewall”, confira se vocês estão na mesma rede (Radmin VPN, Tailscale…) e se a sala ainda está aberta."
        )
    }
}

pub fn end_reason(r: &EndReason, reach: InviteReach) -> (String, bool) {
    let (msg, error) = match r {
        EndReason::Left => (tr!("Você saiu da sala."), false),
        EndReason::RoomClosed => (tr!("O anfitrião encerrou a sala."), false),
        EndReason::Removed => (tr!("Você foi removido da sala pelo anfitrião."), true),
        EndReason::Expired => (tr!("O convite expirou. Peça um novo ao anfitrião."), true),
        EndReason::Rejected(RejectReason::RoomFull) => (tr!("A sala está cheia."), true),
        EndReason::Rejected(RejectReason::Expired) => (tr!("O convite expirou. Peça um novo ao anfitrião."), true),
        EndReason::Rejected(RejectReason::Removed) => (tr!("Você foi removido desta sala."), true),
        EndReason::Rejected(RejectReason::InvalidName) => (tr!("O nome escolhido não é válido."), true),
        EndReason::Rejected(RejectReason::UnsupportedVersion) => {
            (tr!("O anfitrião usa uma versão incompatível do Orbit."), true)
        }
        EndReason::Rejected(RejectReason::Denied) => (tr!("O anfitrião não aceitou sua entrada."), true),
        EndReason::Rejected(RejectReason::BadCredentials) => {
            (tr!("Convite inválido ou substituído. Peça o convite atual ao anfitrião."), true)
        }
        EndReason::Timeout => (no_answer(reach), true),
        EndReason::WrongRoom => (
            tr!(
                "Não foi possível confirmar a identidade da sala. Confira o convite atual com o anfitrião e tente novamente."
            ),
            true,
        ),
        EndReason::Unreachable if reach.internet => (no_answer(reach), true),
        EndReason::Unreachable => (
            tr!(
                "Não foi possível conectar ao anfitrião. Verifique se vocês estão na mesma rede privada (Radmin VPN, Tailscale…) e se a sala está aberta."
            ),
            true,
        ),
        EndReason::ConnectionLost => (tr!("A conexão com o anfitrião foi perdida."), true),
        EndReason::Moved(_) => (tr!("A sala mudou de anfitrião."), false),
    };
    (msg.to_owned(), error)
}

/// Avatar color slot for a name (index into `Theme.avatars`). Derived from
/// the name alone, so everyone in the room sees the same color per person.
pub fn hue(name: &str) -> i32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.trim().to_lowercase().bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    (h % AVATAR_COLORS) as i32
}

/// Must match the length of `Theme.avatars`.
const AVATAR_COLORS: u32 = 9;

pub fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}
