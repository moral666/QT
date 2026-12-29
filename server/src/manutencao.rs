//! O que o relay faz a base sozinho: a limpeza de hora a hora, a copia diaria do `contas.db` e a
//! verificacao depois de arrancar. E o comando que repoe a copia (`relay_server repor-copia`).
//!
//! A copia fica na mesma pasta e com a mesma chave. So ha a ultima, feita com outro nome e
//! conferida antes de tomar o lugar da anterior. Serve para um ficheiro estragado, nao para um
//! disco perdido. As filas nao tem copia.

use crate::base::{self, Chave, Trinco, CONTAS, FILAS};
use crate::contas::{self, Dado, Id};
use crate::filas::{self, Marca};
use crate::mudanca::{self, apagar_se_houver, novo, por_no_sitio};
use crate::store::{agora, dia_da_copia, Store, StoreError, BACKUP_TTL_SECONDS};
use rusqlite::types::Value;
use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A copia diaria do `contas.db`.
pub(crate) const COPIA: &str = "contas-copia.db";
/// A que horas se faz (segundos do dia, UTC).
const HORA_DA_COPIA: u64 = 3 * 3600;
/// Quanto se espera depois de arrancar para ver se os ficheiros estao inteiros, e para fazer a
/// copia se faltar ou for mais velha do que `COPIA_VELHA`.
const DEPOIS_DE_ARRANCAR: Duration = Duration::from_secs(5 * 60);
const COPIA_VELHA: Duration = Duration::from_secs(36 * 3600);
/// Linhas (e mensagens) apagadas em cada transacao da limpeza, para nunca segurar os pedidos.
const LOTE: usize = 100;
/// Linhas fora do prazo tratadas em cada limpeza, no maximo. As outras ficam para a seguinte.
const POR_LIMPEZA: usize = 50_000;

/// Poe a andar a limpeza, a verificacao e a copia diaria.
pub fn arrancar(store: Arc<Store>) {
    let s = store.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            if s.limpar_base().await.is_err() {
                eprintln!("contas e filas: a limpeza falhou");
            }
        }
    });
    tokio::spawn(async move {
        tokio::time::sleep(DEPOIS_DE_ARRANCAR).await;
        match store.verificar_base().await {
            Ok(()) => println!("contas e filas: ficheiros verificados, estao inteiros"),
            Err(e) => eprintln!("AVISO: contas e filas: {e}. Ver \"repor a copia\" em docs/deploy-wss.md"),
        }
        let mut espera = match store.idade_da_copia() {
            Some(idade) if idade < COPIA_VELHA => ate_a_hora(agora() as u64 / 1000),
            _ => Duration::ZERO,
        };
        loop {
            tokio::time::sleep(espera).await;
            match store.copiar_contas().await {
                Ok(mb) => println!("copia diaria das contas feita ({mb} MB)"),
                Err(e) => eprintln!("AVISO: copia diaria das contas por fazer: {e}"),
            }
            espera = ate_a_hora(agora() as u64 / 1000);
        }
    });
}

/// Quanto falta para a proxima `HORA_DA_COPIA`.
fn ate_a_hora(agora_unix: u64) -> Duration {
    let falta = (HORA_DA_COPIA + 86_400 - agora_unix % 86_400) % 86_400;
    Duration::from_secs(if falta == 0 { 86_400 } else { falta })
}

/// Tamanhos para a linha de estatisticas.
pub struct Tamanhos {
    pub contas: u64,
    pub contas_db: u64,
    pub filas_db: u64,
    pub livre: u64,
}

impl Store {
    pub async fn tamanhos(&self) -> Result<Tamanhos, StoreError> {
        let contas = self.disco.contas.ler(|c| Ok(contas::info::<i64>(c, "contas")?.unwrap_or(0).max(0) as u64)).await?;
        let bytes = |caminho: &Path| std::fs::metadata(caminho).map(|m| m.len()).unwrap_or(0);
        Ok(Tamanhos {
            contas,
            contas_db: bytes(&self.disco.contas.caminho),
            filas_db: bytes(&self.disco.filas.caminho),
            livre: crate::blobs::free_bytes(&self.disco.cfg.dir).unwrap_or(0),
        })
    }

    /// Corre `f` numa ligacao propria e devagar (metade do tempo parada), para nao atrasar os
    /// pedidos nem ocupar as ligacoes deles. Uma de cada vez.
    async fn a_parte<T: Send + 'static>(
        &self,
        nome: &'static str,
        f: impl FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let vez = self.disco.manutencao.clone().lock_owned().await;
        let (caminho, chave) = (self.disco.cfg.dir.join(nome), self.disco.cfg.chave.clone());
        let feito = tokio::task::spawn_blocking(move || {
            let _vez = vez;
            let mut c = base::ligar(&caminho, &chave, base::MEM_MANUTENCAO)?;
            devagar(&mut c)?;
            f(&c)
        });
        feito.await.unwrap_or_else(|_| Err(StoreError::Base("trabalho interrompido".into())))
    }

    /// Apaga o que passou do prazo. O que esta fora do prazo ja nao conta para nada (as leituras
    /// veem o prazo); isto so liberta o espaco.
    pub async fn limpar_base(&self) -> Result<(), StoreError> {
        let agora = agora();
        let contas = self.a_parte(CONTAS, move |c| Ok(contas::por_limpar(c, POR_LIMPEZA, agora)?)).await?;
        for lote in contas.chunks(LOTE) {
            let lote = lote.to_vec();
            self.disco.contas.escrever(move |c| Ok(lote.iter().try_for_each(|n| contas::limpar(c, *n, agora))?)).await?;
        }
        for (nome, tabela, chave) in [(CONTAS, "premium", "ordem"), (CONTAS, "copia", "lookup"), (CONTAS, "copia_parte", "n"), (FILAS, "marca", "id")] {
            let sql = format!("SELECT {chave} FROM {tabela} WHERE expira <= ?1 LIMIT {POR_LIMPEZA}");
            let velhas = self
                .a_parte(nome, move |c| Ok(c.prepare(&sql)?.query_map([agora], |r| r.get::<_, Value>(0))?.collect::<rusqlite::Result<Vec<_>>>()?))
                .await?;
            let base = if nome == CONTAS { &self.disco.contas } else { &self.disco.filas };
            for lote in velhas.chunks(LOTE) {
                let (lote, sql) = (lote.to_vec(), format!("DELETE FROM {tabela} WHERE {chave} = ?1 AND expira <= ?2"));
                base.escrever(move |c| Ok(lote.iter().try_for_each(|k| c.prepare_cached(&sql)?.execute(params![k, agora]).map(drop))?)).await?;
            }
        }
        let filas = self.a_parte(FILAS, move |c| Ok(filas::por_limpar(c, POR_LIMPEZA, agora)?)).await?;
        for fila in filas {
            while !self.disco.filas.escrever(move |c| Ok(filas::limpar(c, fila, LOTE, agora)?)).await? {}
        }
        // No fim, para o que se apagou nesta hora sair tambem dos ficheiros `-wal`.
        for nome in [CONTAS, FILAS] {
            self.a_parte(nome, |c| Ok(base::cortar_wal(c)?)).await?;
        }
        Ok(())
    }

    /// Le os dois ficheiros todos e ve se estao inteiros.
    pub async fn verificar_base(&self) -> Result<(), StoreError> {
        for nome in [CONTAS, FILAS] {
            self.a_parte(nome, base::conferir_ficheiro).await.map_err(|e| StoreError::Base(format!("{nome}: {e}")))?;
        }
        Ok(())
    }

    /// Ha quanto tempo se fez a ultima copia.
    pub fn idade_da_copia(&self) -> Option<Duration> {
        std::fs::metadata(self.disco.cfg.dir.join(COPIA)).ok()?.modified().ok()?.elapsed().ok()
    }

    /// Faz a copia do `contas.db` e troca-a pela anterior. Devolve o tamanho dela em MB.
    pub async fn copiar_contas(&self) -> Result<u64, StoreError> {
        let (dir, reserva, chave) = (self.disco.cfg.dir.clone(), self.disco.cfg.min_livre_bytes, self.disco.cfg.chave.clone());
        self.a_parte(CONTAS, move |c| {
            let disco = |e: std::io::Error| StoreError::Base(e.to_string());
            let copia = dir.join(COPIA);
            let tmp = novo(&copia);
            apagar_se_houver(&tmp)?;
            let tamanho = std::fs::metadata(dir.join(CONTAS)).map_err(disco)?.len();
            if crate::blobs::free_bytes(&dir).is_some_and(|livre| livre < tamanho.saturating_add(reserva)) {
                return Err(StoreError::Base(format!("sem espaco ({} MB mais a reserva de {} MB)", tamanho.div_ceil(MB), reserva / MB)));
            }
            let feita = (|| {
                let destino = tmp.to_str().ok_or_else(|| StoreError::Base("nome da pasta".into()))?;
                // O SQLite aceita um ficheiro vazio, e assim so o relay o pode ler.
                base::ficheiro_novo(&tmp).map_err(disco)?;
                c.execute("VACUUM INTO ?1", [destino])?;
                std::fs::File::open(&tmp).and_then(|f| f.sync_all()).map_err(disco)?;
                let mut c = base::reler(&tmp, &chave)?;
                devagar(&mut c)?;
                base::conferir_ficheiro(&c)
            })();
            if feita.is_err() {
                let _ = apagar_se_houver(&tmp);
            }
            feita?;
            por_no_sitio(&tmp, &copia)?;
            Ok(std::fs::metadata(&copia).map_err(disco)?.len().div_ceil(MB))
        })
        .await
    }
}

const MB: u64 = 1024 * 1024;

/// Metade do tempo parado: 10 ms a trabalhar, 10 ms a espera.
fn devagar(c: &mut Connection) -> Result<(), StoreError> {
    let mut desde = Instant::now();
    c.progress_handler(
        1000,
        Some(move || {
            if desde.elapsed() > Duration::from_millis(10) {
                std::thread::sleep(Duration::from_millis(10));
                desde = Instant::now();
            }
            false
        }),
    )?;
    Ok(())
}

/// Troca o `contas.db` pela copia diaria, com o relay parado. As one-time prekeys da copia podem
/// ja ter sido entregues: saem todas, e as apps mandam outras. As contas apagadas e os banimentos
/// desde a copia voltam a valer pelas marcas de `filas.db`. O ficheiro que la estava fica na pasta
/// com outro nome. Se o que falta e o `filas.db`, faz-se um vazio e as contas ficam como estao.
/// Devolve o que dizer ao operador.
pub fn repor_copia(dir: &Path, chave: &Chave) -> Result<String, String> {
    let _trinco = Trinco::fechar(dir)?;
    trocar_pela_copia(dir, chave).map_err(|e| e.to_string())
}

fn trocar_pela_copia(dir: &Path, chave: &Chave) -> Result<String, StoreError> {
    let disco = |o_que: &'static str| move |e: std::io::Error| StoreError::Base(format!("{o_que} ({e})"));
    let (copia, contas, filas) = (dir.join(COPIA), dir.join(CONTAS), dir.join(FILAS));
    let faltam_filas = !filas.try_exists().map_err(disco("filas"))?;
    if faltam_filas && mudanca::ja_criada(dir) && contas_inteiras(&contas, chave) {
        filas_vazias(&filas, chave)?;
        return Ok(format!("O {FILAS} recomecou vazio. O {CONTAS} esta inteiro e ficou como estava"));
    }
    let feita = std::fs::metadata(&copia).map_err(disco("nao ha copia"))?;
    {
        let c = base::reler(&copia, chave)?;
        base::conferir_ficheiro(&c)?;
        contas::conferir_versao(&c, COPIA, contas::VERSAO)?;
    }
    if faltam_filas {
        filas_vazias(&filas, chave)?;
    }
    let nova = novo(&contas);
    apagar_se_houver(&nova)?;
    std::fs::copy(&copia, &nova).map_err(disco("copiar"))?;
    {
        let f = base::ligar_so_leitura(&filas, chave, 1024)?;
        contas::conferir_versao(&f, FILAS, filas::VERSAO)?;
        let mut c = base::ligar_para_mudar(&nova, chave)?;
        let t = c.transaction()?;
        t.execute_batch("DELETE FROM prekeys; UPDATE conta SET prekeys_ate = NULL;")?;
        for id in filas::marcadas(&f, Marca::Apagada, agora())? {
            contas::apagar(&t, &id)?;
            if let Some(lookup) = contas::ver::<Id>(&t, &id, Dado::Copia, agora())? {
                contas::tirar_copia(&t, &lookup)?;
                contas::tirar(&t, &id, Dado::Copia)?;
                crate::replicas::copia_mudou(&t, &id, dia_da_copia(BACKUP_TTL_SECONDS))?;
            }
        }
        for id in filas::marcadas(&f, Marca::Banida, agora())? {
            contas::banir(&t, &id)?;
        }
        for id in filas::marcadas(&f, Marca::Levantada, agora())? {
            contas::levantar(&t, &id)?;
        }
        mudanca::em_uso(&t)?;
        t.commit()?;
        c.close().map_err(|(_, e)| e)?;
    }
    std::fs::File::open(&nova).and_then(|f| f.sync_all()).map_err(disco("fsync"))?;
    let sufixo = format!(".antes-de-repor-{}", agora() / 1000);
    // O `-wal` vai com o ficheiro dele: junto do novo estragava-o.
    for fim in ["-wal", ""] {
        let velho = mudanca::com_sufixo(&contas, fim);
        match std::fs::rename(&velho, mudanca::com_sufixo(&contas, &format!("{sufixo}{fim}"))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(disco("mudar o nome")(e)),
            _ => {}
        }
    }
    por_no_sitio(&nova, &contas)?;
    mudanca::gravar_marca(dir, chave)?;
    let horas = feita.modified().ok().and_then(|m| m.elapsed().ok()).map_or(0, |d| d.as_secs() / 3600);
    Ok(format!("Copia reposta (feita ha {horas} horas). O que mudou desde entao perdeu-se; o {CONTAS} que la estava ficou com o nome a acabar em {sufixo}"))
}

fn contas_inteiras(caminho: &Path, chave: &Chave) -> bool {
    base::ligar(caminho, chave, base::MEM_MANUTENCAO)
        .and_then(|c| {
            contas::conferir_versao(&c, CONTAS, contas::VERSAO)?;
            base::conferir_ficheiro(&c)
        })
        .is_ok()
}

/// Um `filas.db` novo. Os ids das mensagens ficam acima de todos os que ja foram dados.
fn filas_vazias(caminho: &Path, chave: &Chave) -> Result<(), StoreError> {
    apagar_se_houver(&novo(caminho))?;
    let f = base::criar(&novo(caminho), chave, filas::ESQUEMA)?;
    filas::guardar_ultimo_id(&f, agora())?;
    base::fechar_novo(f, &novo(caminho))?;
    por_no_sitio(&novo(caminho), caminho)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copia_e_as_tres_da_manha() {
        assert_eq!(ate_a_hora(0), Duration::from_secs(3 * 3600));
        assert_eq!(ate_a_hora(86_400 * 20_000 + 3 * 3600 - 1), Duration::from_secs(1));
        assert_eq!(ate_a_hora(86_400 * 20_000 + 3 * 3600), Duration::from_secs(86_400));
        assert_eq!(ate_a_hora(86_400 * 20_000 + 4 * 3600), Duration::from_secs(23 * 3600));
    }
}
