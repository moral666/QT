//! Estatisticas ANONIMAS do relay: so contagens, sem IDs, IPs, chaves nem
//! conteudo. Servem para ver o estado do servico (ex.: "ha envios mas nenhuma
//! entrega") sem criar um registo de metadados de quem fala com quem.
//!
//! O binario `relay_server` escreve uma linha por minuto com os valores do
//! ultimo minuto (`sudo journalctl -u qt-relay -f`).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Default)]
pub struct Stats {
    /// Ligacoes abertas neste momento (nao e reposto a cada minuto).
    pub active: AtomicU64,
    pub connections: AtomicU64,
    pub rejected_busy: AtomicU64,
    pub handshake_failed: AtomicU64,
    pub auth_ok: AtomicU64,
    pub auth_failed: AtomicU64,
    pub bundles_registered: AtomicU64,
    pub bundles_fetched: AtomicU64,
    pub bundles_not_found: AtomicU64,
    pub sends: AtomicU64,
    pub queue_full: AtomicU64,
    pub fetches: AtomicU64,
    /// Pedidos `WaitMessages` recebidos (apps em modo de entrega imediata).
    pub wait_requests: AtomicU64,
    /// Pedidos `WaitMessages` que ficaram a espera (fila vazia no momento do pedido).
    pub waits: AtomicU64,
    pub delivered: AtomicU64,
    pub acked: AtomicU64,
    pub invalid_requests: AtomicU64,
    pub internal_errors: AtomicU64,
    pub blob_uploads: AtomicU64,
    pub blob_downloads: AtomicU64,
    /// Contas apagadas pelo proprio utilizador (`DeleteAccount`).
    pub accounts_deleted: AtomicU64,
    pub reports: AtomicU64,
    pub bans: AtomicU64,
    pub backups_saved: AtomicU64,
    pub backups_restored: AtomicU64,
    /// Tokens de notificacoes registados (`RegisterPushToken`).
    pub push_registered: AtomicU64,
    /// Campainhas enviadas a Google (FCM) e as que falharam.
    pub pushes: AtomicU64,
    pub push_failed: AtomicU64,
    /// Ligacoes recusadas por haver demasiadas por autenticar (`limits.rs`).
    pub rejected_unauthenticated: AtomicU64,
    /// Ligacoes antigas fechadas porque a mesma conta abriu uma nova acima do maximo.
    pub closed_oldest: AtomicU64,
    /// Registos de conta nova recusados por falta de prova de trabalho valida.
    pub pow_rejected: AtomicU64,
    /// Pedidos recusados por passarem o limite por conta (todos os tipos juntos).
    pub rate_limited: AtomicU64,
    /// O mesmo, por tipo (desde a 1.0.4): envios de contas com mais e com menos de um dia,
    /// pedidos de bundle, registos, copias de recuperacao, anexos e comunidade.
    pub limited_send: AtomicU64,
    pub limited_send_new: AtomicU64,
    pub limited_bundle: AtomicU64,
    pub limited_register: AtomicU64,
    pub limited_backup: AtomicU64,
    pub limited_blob: AtomicU64,
    pub limited_community: AtomicU64,
    /// Confirmacoes de mensagens que esta ligacao nao recebeu.
    pub limited_ack: AtomicU64,
    /// One-time prekeys entregues com um bundle.
    pub otpks_served: AtomicU64,
    /// Escritas recusadas (envio, token, anexo) a contas sem bundle no relay.
    pub not_registered: AtomicU64,
    /// Envios recusados para IDs sem bundle (inexistentes ou expirados).
    pub recipient_unknown: AtomicU64,
    /// Federacao: mensagens enviadas para contas de outros relays / recebidas de outros relays.
    pub fed_out: AtomicU64,
    pub fed_in: AtomicU64,
    /// Federacao: pedidos encaminhados (bundles, anexos, copias) para outros relays.
    pub fed_lookups: AtomicU64,
    /// Federacao: entregas que falharam porque o outro relay nao respondeu.
    pub fed_unavailable: AtomicU64,
    /// Federacao: anexos que nao se conseguiram apagar, aqui a pedido de outro relay ou la.
    pub fed_blob_delete_failed: AtomicU64,
    /// Federacao: contas por verificar que ficaram para a volta seguinte por uma falha.
    pub fed_verify_failed: AtomicU64,
    /// Federacao: contas com mensagens por encaminhar que ficaram para a volta seguinte.
    pub fed_forward_failed: AtomicU64,
    /// Contas novas registadas e recusadas (teto do relay ou memoria).
    pub accounts_new: AtomicU64,
    pub accounts_new_refused: AtomicU64,
    /// Provas de trabalho por verificar porque o limite do relay chegou.
    pub pow_limited: AtomicU64,
    /// Bytes enviados aos clientes.
    pub egress_bytes: AtomicU64,
    /// Ligacoes sem conta fechadas (fim do prazo, ou para dar lugar a outras).
    pub unregistered_closed: AtomicU64,
    // Valores atuais (nao sao contagens do intervalo).
    /// Memoria do Redis, em percentagem de `maxmemory`.
    pub redis_mem_pct: AtomicU64,
    /// MB reservados para anexos.
    pub blobs_reserved_mb: AtomicU64,
    /// Denuncias guardadas.
    pub reports_stored: AtomicU64,
    /// Contas neste relay, tamanho dos dois ficheiros da base e espaco livre no disco dela (MB).
    pub accounts: AtomicU64,
    pub accounts_db_mb: AtomicU64,
    pub queues_db_mb: AtomicU64,
    pub disk_free_mb: AtomicU64,
}

pub static STATS: Stats = Stats {
    active: AtomicU64::new(0),
    connections: AtomicU64::new(0),
    rejected_busy: AtomicU64::new(0),
    handshake_failed: AtomicU64::new(0),
    auth_ok: AtomicU64::new(0),
    auth_failed: AtomicU64::new(0),
    bundles_registered: AtomicU64::new(0),
    bundles_fetched: AtomicU64::new(0),
    bundles_not_found: AtomicU64::new(0),
    sends: AtomicU64::new(0),
    queue_full: AtomicU64::new(0),
    fetches: AtomicU64::new(0),
    wait_requests: AtomicU64::new(0),
    waits: AtomicU64::new(0),
    delivered: AtomicU64::new(0),
    acked: AtomicU64::new(0),
    invalid_requests: AtomicU64::new(0),
    internal_errors: AtomicU64::new(0),
    blob_uploads: AtomicU64::new(0),
    blob_downloads: AtomicU64::new(0),
    accounts_deleted: AtomicU64::new(0),
    reports: AtomicU64::new(0),
    bans: AtomicU64::new(0),
    backups_saved: AtomicU64::new(0),
    backups_restored: AtomicU64::new(0),
    push_registered: AtomicU64::new(0),
    pushes: AtomicU64::new(0),
    push_failed: AtomicU64::new(0),
    rejected_unauthenticated: AtomicU64::new(0),
    closed_oldest: AtomicU64::new(0),
    pow_rejected: AtomicU64::new(0),
    rate_limited: AtomicU64::new(0),
    limited_send: AtomicU64::new(0),
    limited_send_new: AtomicU64::new(0),
    limited_bundle: AtomicU64::new(0),
    limited_register: AtomicU64::new(0),
    limited_backup: AtomicU64::new(0),
    limited_blob: AtomicU64::new(0),
    limited_community: AtomicU64::new(0),
    limited_ack: AtomicU64::new(0),
    otpks_served: AtomicU64::new(0),
    not_registered: AtomicU64::new(0),
    recipient_unknown: AtomicU64::new(0),
    fed_out: AtomicU64::new(0),
    fed_in: AtomicU64::new(0),
    fed_lookups: AtomicU64::new(0),
    fed_unavailable: AtomicU64::new(0),
    fed_blob_delete_failed: AtomicU64::new(0),
    fed_verify_failed: AtomicU64::new(0),
    fed_forward_failed: AtomicU64::new(0),
    accounts_new: AtomicU64::new(0),
    accounts_new_refused: AtomicU64::new(0),
    pow_limited: AtomicU64::new(0),
    egress_bytes: AtomicU64::new(0),
    unregistered_closed: AtomicU64::new(0),
    redis_mem_pct: AtomicU64::new(0),
    blobs_reserved_mb: AtomicU64::new(0),
    reports_stored: AtomicU64::new(0),
    accounts: AtomicU64::new(0),
    accounts_db_mb: AtomicU64::new(0),
    queues_db_mb: AtomicU64::new(0),
    disk_free_mb: AtomicU64::new(0),
};

pub fn inc(c: &AtomicU64) {
    c.fetch_add(1, Relaxed);
}

/// Um pedido recusado pelo limite por conta: conta no total e no tipo.
pub fn limitado(tipo: &AtomicU64) {
    inc(&STATS.rate_limited);
    inc(tipo);
}

pub fn add(c: &AtomicU64, n: u64) {
    c.fetch_add(n, Relaxed);
}

/// Linha do ultimo intervalo (e repoe os contadores do intervalo). `None` se
/// nao houve atividade nenhuma (para nao encher o registo sem razao).
pub fn take_line(s: &Stats) -> Option<String> {
    let t = |c: &AtomicU64| c.swap(0, Relaxed);
    let v = [
        ("ligacoes", t(&s.connections)),
        ("ocupado", t(&s.rejected_busy)),
        ("handshake_falhou", t(&s.handshake_failed)),
        ("auth_ok", t(&s.auth_ok)),
        ("auth_falhou", t(&s.auth_failed)),
        ("bundles_publicados", t(&s.bundles_registered)),
        ("bundles_pedidos", t(&s.bundles_fetched)),
        ("bundle_nao_encontrado", t(&s.bundles_not_found)),
        ("envios", t(&s.sends)),
        ("fila_cheia", t(&s.queue_full)),
        ("pedidos_de_mensagens", t(&s.fetches)),
        ("pedidos_espera", t(&s.wait_requests)),
        ("esperas", t(&s.waits)),
        ("mensagens_entregues", t(&s.delivered)),
        ("confirmadas", t(&s.acked)),
        ("pedidos_invalidos", t(&s.invalid_requests)),
        ("erros_internos", t(&s.internal_errors)),
        ("anexos_enviados", t(&s.blob_uploads)),
        ("anexos_descarregados", t(&s.blob_downloads)),
        ("contas_apagadas", t(&s.accounts_deleted)),
        ("denuncias", t(&s.reports)),
        ("banidas", t(&s.bans)),
        ("copias_guardadas", t(&s.backups_saved)),
        ("copias_pedidas", t(&s.backups_restored)),
        ("tokens_notificacao", t(&s.push_registered)),
        ("notificacoes", t(&s.pushes)),
        ("notificacoes_falhadas", t(&s.push_failed)),
        ("por_autenticar_cheio", t(&s.rejected_unauthenticated)),
        ("antigas_fechadas", t(&s.closed_oldest)),
        ("sem_prova_de_trabalho", t(&s.pow_rejected)),
        ("limite_por_conta", t(&s.rate_limited)),
        ("otpks_entregues", t(&s.otpks_served)),
        ("sem_registo", t(&s.not_registered)),
        ("destinatario_desconhecido", t(&s.recipient_unknown)),
        ("fed_enviadas", t(&s.fed_out)),
        ("fed_recebidas", t(&s.fed_in)),
        ("fed_pedidos", t(&s.fed_lookups)),
        ("fed_indisponivel", t(&s.fed_unavailable)),
        ("contas_novas", t(&s.accounts_new)),
        ("contas_novas_recusadas", t(&s.accounts_new_refused)),
        ("provas_por_verificar", t(&s.pow_limited)),
        ("saida_kb", t(&s.egress_bytes) / 1024),
        ("sem_conta_fechadas", t(&s.unregistered_closed)),
        ("limite_envios", t(&s.limited_send)),
        ("limite_envios_conta_nova", t(&s.limited_send_new)),
        ("limite_bundles", t(&s.limited_bundle)),
        ("limite_registos", t(&s.limited_register)),
        ("limite_copias", t(&s.limited_backup)),
        ("limite_anexos", t(&s.limited_blob)),
        ("limite_comunidade", t(&s.limited_community)),
        ("limite_confirmacoes", t(&s.limited_ack)),
        ("fed_apagar_anexo_falhou", t(&s.fed_blob_delete_failed)),
        ("fed_verificar_falhou", t(&s.fed_verify_failed)),
        ("fed_encaminhar_falhou", t(&s.fed_forward_failed)),
    ];
    let active = s.active.load(Relaxed);
    if active == 0 && v.iter().all(|(_, n)| *n == 0) {
        return None;
    }
    let body: Vec<String> = v.iter().map(|(k, n)| format!("{k}={n}")).collect();
    let now = format!(
        "sem_conta={} redis_mem_pct={} anexos_reservados_mb={} denuncias_guardadas={} contas={} contas_db_mb={} filas_db_mb={} disco_livre_mb={}",
        crate::limits::UnregisteredSlot::now(),
        s.redis_mem_pct.load(Relaxed),
        s.blobs_reserved_mb.load(Relaxed),
        s.reports_stored.load(Relaxed),
        s.accounts.load(Relaxed),
        s.accounts_db_mb.load(Relaxed),
        s.queues_db_mb.load(Relaxed),
        s.disk_free_mb.load(Relaxed),
    );
    Some(format!("stats 60s: ativas={active} {} {now}", body.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linha_so_com_contagens_e_repoe_o_intervalo() {
        let s = Stats::default();
        assert!(take_line(&s).is_none(), "sem atividade nao escreve nada");
        inc(&s.sends);
        add(&s.delivered, 3);
        let l = take_line(&s).unwrap();
        assert!(l.contains("envios=1") && l.contains("mensagens_entregues=3"), "{l}");
        assert!(take_line(&s).is_none(), "os contadores do intervalo foram repostos");
    }
}

#[cfg(test)]
mod tests_limites {
    use super::*;

    #[test]
    fn limite_por_tipo_na_linha() {
        let antes = STATS.limited_send_new.load(Relaxed);
        limitado(&STATS.limited_send_new);
        assert!(STATS.limited_send_new.load(Relaxed) > antes);
        let s = Stats::default();
        s.rate_limited.store(5, Relaxed);
        s.limited_send.store(2, Relaxed);
        s.limited_bundle.store(3, Relaxed);
        let linha = take_line(&s).unwrap();
        for campo in ["limite_por_conta=5", "limite_envios=2", "limite_bundles=3", "limite_envios_conta_nova=0", "limite_registos=0", "limite_copias=0", "limite_anexos=0", "limite_comunidade=0"] {
            assert!(linha.contains(campo), "{campo} em {linha}");
        }
        // Os contadores por tipo ficam antes dos parenteses (o Sealer Control so le essa parte).
        assert!(linha.find("limite_comunidade").unwrap() < linha.find('(').unwrap_or(usize::MAX));
        // Os da base no fim, a seguir aos que ja havia: os nomes e a ordem dos outros nao mudam.
        assert!(linha.ends_with("denuncias_guardadas=0 contas=0 contas_db_mb=0 filas_db_mb=0 disco_livre_mb=0"), "{linha}");
    }
}
