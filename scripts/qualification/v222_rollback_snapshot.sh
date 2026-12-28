#!/usr/bin/env bash
# Snapshot or restore only a disposable v2.2.2 default-profile installation.
set -euo pipefail
umask 077

usage() {
    echo "usage: $0 snapshot SOURCE_ROOT SOURCE_PROJECT BACKUP_DIR | restore BACKUP_DIR TARGET_ROOT TARGET_PROJECT TARGET_PORT_BASE" >&2
    exit 2
}

safe_root() {
    local path
    path=$(realpath -m -- "$1")
    [[ "$path" =~ ^/tmp/decepticon-rollback-[A-Za-z0-9-]+$ ]] || {
        echo "refusing non-disposable root: $path" >&2
        exit 1
    }
    printf '%s\n' "$path"
}

safe_project() {
    [[ "$1" =~ ^dcrollback[a-z0-9]+$ && ${#1} -le 32 ]] || {
        echo "refusing non-disposable Compose project: $1" >&2
        exit 1
    }
}

require_stopped() {
    local running
    running=$(docker ps --filter "label=com.docker.compose.project=$1" --format '{{.ID}}')
    [[ -z "$running" ]] || {
        echo "stop all containers in disposable project $1 before copying volumes" >&2
        exit 1
    }
}

require_fresh_project() {
    local project=$1
    local containers volumes networks
    containers=$(docker ps -a --filter "label=com.docker.compose.project=$project" --format '{{.ID}}')
    volumes=$(docker volume ls --filter "label=com.docker.compose.project=$project" --format '{{.Name}}')
    networks=$(docker network ls --filter "label=com.docker.compose.project=$project" --format '{{.Name}}')
    [[ -z "$containers" && -z "$volumes" && -z "$networks" ]] || {
        echo "restore requires a new Compose project without existing containers, volumes or networks: $project" >&2
        exit 1
    }
}

require_owned_volume() {
    local name="${1}_${2}" owner kind users
    owner=$(docker volume inspect --format '{{ index .Labels "com.docker.compose.project" }}' "$name")
    kind=$(docker volume inspect --format '{{ index .Labels "com.docker.compose.volume" }}' "$name")
    [[ "$owner" == "$1" && "$kind" == "$2" ]] || {
        echo "refusing volume without exact disposable Compose ownership: $name" >&2
        exit 1
    }
    users=$(docker ps --filter "volume=$name" --format '{{.ID}}')
    [[ -z "$users" ]] || {
        echo "stop every writer of $name before copying it" >&2
        exit 1
    }
}

volumes=(langgraph_data postgres_data neo4j_data neo4j_logs)
[[ $# -ge 4 ]] || usage
action=$1
case "$action" in
    snapshot)
        [[ $# -eq 4 ]] || usage
        root=$(safe_root "$2")
        project=$3
        safe_project "$project"
        backup=$(realpath -m -- "$4")
        [[ "$backup" =~ ^${root}/backups/[A-Za-z0-9-]+$ && ! -e "$backup" && ! -L "$backup" ]] || {
            echo "backup must be a new directory under $root/backups" >&2
            exit 1
        }
        [[ -f "$root/user/.decepticon/.version" && -f "$root/user/.decepticon/.env" && -f "$root/user/.local/bin/decepticon" ]] || {
            echo "configured official installed home and launcher are required" >&2
            exit 1
        }
        [[ ! -L "$root/user/.decepticon" && ! -L "$root/user/.local/bin/decepticon" ]] || {
            echo "external launcher/home symlinks need a separate backup plan" >&2
            exit 1
        }
        if find "$root/user/.decepticon" -type l -print -quit | grep -q .; then
            echo "external home symlinks need a separate backup plan" >&2
            exit 1
        fi
        [[ "$(cat "$root/user/.decepticon/.version")" == 2.2.2 ]] || {
            echo "expected an unmodified v2.2.2 installation" >&2
            exit 1
        }
        grep -Fxq "DECEPTICON_HOME=$root/user/.decepticon" "$root/user/.decepticon/.env"
        grep -Fxq "DECEPTICON_COMPOSE_PROJECT=$project" "$root/user/.decepticon/.env"
        [[ "$(sha256sum "$root/user/.local/bin/decepticon" | cut -d' ' -f1)" == \
            0916498688d10eafd751d1a11a4c153fe01c056c3945d607c06c8e6c6dfd7f93 ]] || {
            echo "launcher is not the published v2.2.2 Linux asset" >&2
            exit 1
        }
        require_stopped "$project"
        python3 "$(dirname "$0")/check_v222_running_mounts.py" "$root/user/.decepticon"
        actual_volumes=$(docker volume ls --filter "label=com.docker.compose.project=$project" --format '{{.Name}}' | sort)
        expected_volumes=$(printf '%s\n' "${volumes[@]/#/${project}_}" | sort)
        [[ "$actual_volumes" == "$expected_volumes" ]] || {
            echo "non-default or missing project volumes require a separate backup scope" >&2
            exit 1
        }
        for suffix in "${volumes[@]}"; do
            require_owned_volume "$project" "$suffix"
        done
        mkdir -p -- "$backup"
        tar -C "$root/user" -cpf "$backup/home.tar" .decepticon
        tar -C "$root/user" -cpf "$backup/launcher.tar" .local/bin/decepticon
        for suffix in "${volumes[@]}"; do
            docker run --rm \
                --mount "type=volume,src=${project}_${suffix},dst=/source,readonly" \
                --mount "type=bind,src=$backup,dst=/backup" \
                alpine:3.20 tar -C /source -cpf "/backup/${suffix}.tar" .
        done
        printf 'source_project=%s\nsource_root=%s\n' "$project" "$root" > "$backup/provenance.txt"
        (cd "$backup" && sha256sum home.tar launcher.tar "${volumes[@]/%/.tar}" provenance.txt > SHA256SUMS)
        python3 "$(dirname "$0")/check_v222_rollback_archive.py" "$backup"
        echo "snapshot complete: $backup"
        ;;
    restore)
        [[ $# -eq 5 ]] || usage
        backup=$(realpath -- "$2")
        root=$(safe_root "$3")
        project=$4
        safe_project "$project"
        port_base=$5
        [[ "$port_base" =~ ^[0-9]+$ && "$port_base" -ge 20000 && "$port_base" -le 60000 ]] || {
            echo "target port base must be 20000..60000" >&2
            exit 1
        }
        [[ "$backup" =~ ^/tmp/decepticon-rollback-[A-Za-z0-9-]+/backups/[A-Za-z0-9-]+$ && ! -e "$root/user" && ! -L "$root/user" ]] || {
            echo "restore requires this script's backup and a fresh disposable root" >&2
            exit 1
        }
        python3 "$(dirname "$0")/check_v222_rollback_archive.py" "$backup"
        source_project=$(sed -n 's/^source_project=//p' "$backup/provenance.txt")
        source_root=$(sed -n 's/^source_root=//p' "$backup/provenance.txt")
        [[ "$project" != "$source_project" && "$root" != "$source_root" ]] || {
            echo "restore requires a different disposable root and project" >&2
            exit 1
        }
        require_fresh_project "$project"
        mkdir -p -- "$root/user"
        tar -C "$root/user" -xpf "$backup/home.tar"
        tar -C "$root/user" -xpf "$backup/launcher.tar"
        # A clone must never start with the source's absolute mounts/project.
        mv "$root/user/.decepticon/.env" "$root/user/.decepticon/.env.unbound"
        python3 "$(dirname "$0")/rebind_v222_restore.py" \
            "$backup/provenance.txt" "$root/user/.decepticon" "$project" \
            "$port_base" "$root/user/.decepticon/.env.unbound"
        for suffix in "${volumes[@]}"; do
            docker volume create \
                --label "com.docker.compose.project=$project" \
                --label "com.docker.compose.volume=$suffix" \
                "${project}_${suffix}" >/dev/null
            docker run --rm \
                --mount "type=volume,src=${project}_${suffix},dst=/target" \
                --mount "type=bind,src=$backup,dst=/backup,readonly" \
                alpine:3.20 tar -C /target -xpf "/backup/${suffix}.tar"
        done
        echo "restored previous installation into $root; start only with the previous launcher and isolated project $project"
        ;;
    *) usage ;;
esac
