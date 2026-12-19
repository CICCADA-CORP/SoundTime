#!/usr/bin/env bash
# ──────────────────────────────────────────────────────────────────
#  SoundTime — One-Click Installer
#  https://github.com/CICCADA-CORP/SoundTime
#
#  Usage:
#    curl -fsSL https://raw.githubusercontent.com/CICCADA-CORP/SoundTime/main/install.sh | bash
#    or:
#    wget -qO- https://raw.githubusercontent.com/CICCADA-CORP/SoundTime/main/install.sh | bash
#
#  What it does:
#    1. Checks prerequisites (Docker, Docker Compose, git)
#    2. Clones the repository (or updates if already present)
#    3. Generates a secure .env with random secrets
#    4. Pulls multi-arch Docker images (amd64 / arm64)
#    5. Starts all services
# ──────────────────────────────────────────────────────────────────
set -euo pipefail

# ── Colors & helpers ─────────────────────────────────────────────
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m' # No Color

info()    { printf "${BLUE}[INFO]${NC}    %s\n" "$*"; }
success() { printf "${GREEN}[OK]${NC}      %s\n" "$*"; }
warn()    { printf "${YELLOW}[WARN]${NC}    %s\n" "$*"; }
error()   { printf "${RED}[ERROR]${NC}   %s\n" "$*" >&2; }
fatal()   { error "$*"; exit 1; }

# ── Banner ───────────────────────────────────────────────────────
banner() {
  printf "\n${CYAN}${BOLD}"
  cat << 'EOF'
   ____                        _ _____ _
  / ___|  ___  _   _ _ __   __| |_   _(_)_ __ ___   ___
  \___ \ / _ \| | | | '_ \ / _` | | | | | '_ ` _ \ / _ \
   ___) | (_) | |_| | | | | (_| | | | | | | | | | |  __/
  |____/ \___/ \__,_|_| |_|\__,_| |_| |_|_| |_| |_|\___|

EOF
  printf "${NC}"
  printf "  ${BOLD}Self-hosted music streaming with P2P sharing${NC}\n"
  printf "  ${CYAN}https://github.com/CICCADA-CORP/SoundTime${NC}\n\n"
}

# ── Prerequisite checks ─────────────────────────────────────────
check_command() {
  if ! command -v "$1" &>/dev/null; then
    return 1
  fi
  return 0
}

check_prerequisites() {
  info "Checking prerequisites..."

  local missing=()

  # Docker
  if check_command docker; then
    local docker_version
    docker_version=$(docker --version 2>/dev/null | grep -oE '[0-9]+\.[0-9]+' | head -1)
    success "Docker ${docker_version} found"
  else
    missing+=("docker")
  fi

  # Docker Compose (v2 plugin or standalone)
  if docker compose version &>/dev/null 2>&1; then
    local compose_version
    compose_version=$(docker compose version --short 2>/dev/null || echo "v2+")
    success "Docker Compose ${compose_version} found"
  elif check_command docker-compose; then
    warn "Legacy docker-compose found — consider upgrading to Docker Compose V2"
    success "Docker Compose (legacy) found"
  else
    missing+=("docker-compose")
  fi

  # Git
  if check_command git; then
    success "git found"
  else
    missing+=("git")
  fi

  # curl or wget can check readiness after startup.
  if check_command curl || check_command wget; then
    success "HTTP client found"
  fi

  if [ ${#missing[@]} -gt 0 ]; then
    echo ""
    error "Missing required tools: ${missing[*]}"
    echo ""
    printf "  Install them first:\n"
    case "$(uname -s)" in
      Linux*)
        printf "    ${BOLD}Ubuntu/Debian:${NC}  sudo apt update && sudo apt install -y docker.io docker-compose-v2 git\n"
        printf "    ${BOLD}Fedora/RHEL:${NC}    sudo dnf install -y docker docker-compose git\n"
        printf "    ${BOLD}Arch:${NC}           sudo pacman -S docker docker-compose git\n"
        ;;
      Darwin*)
        printf "    ${BOLD}macOS:${NC}          brew install --cask docker && brew install git\n"
        printf "                  (or install Docker Desktop from https://docker.com/products/docker-desktop)\n"
        ;;
      *)
        printf "    See https://docs.docker.com/get-docker/ for installation instructions.\n"
        ;;
    esac
    echo ""
    fatal "Please install the missing tools and re-run this script."
  fi

  # Docker daemon running?
  if ! docker info &>/dev/null 2>&1; then
    echo ""
    error "Docker daemon is not running."
    case "$(uname -s)" in
      Linux*)  printf "  Start it with: ${BOLD}sudo systemctl start docker${NC}\n" ;;
      Darwin*) printf "  Open ${BOLD}Docker Desktop${NC} and wait for it to start.\n" ;;
    esac
    fatal "Start Docker and re-run this script."
  fi
  success "Docker daemon is running"
}

# ── Install directory & web port ─────────────────────────────────
INSTALL_DIR="${SOUNDTIME_INSTALL_DIR:-$HOME/soundtime}"
REPO_URL="https://github.com/CICCADA-CORP/SoundTime.git"
REQUESTED_PORT="${PORT:-${NGINX_PORT:-}}"
PORT=""

# Return 0 when the TCP port is occupied, 1 when it is free, and 2 when
# neither ss nor netstat is available to perform the check.
port_in_use() {
  local port="$1" listeners
  if check_command ss && listeners=$(ss -ltnH 2>/dev/null); then
    printf '%s\n' "$listeners" | awk -v port="$port" '
      $4 ~ (":" port "$") { found=1 }
      END { exit found ? 0 : 1 }
    '
    return $?
  fi
  if check_command netstat && listeners=$(netstat -an 2>/dev/null); then
    printf '%s\n' "$listeners" | awk -v port="$port" '
      toupper($NF) == "LISTEN" && ($4 ~ (":" port "$") || $4 ~ ("\\." port "$")) { found=1 }
      END { exit found ? 0 : 1 }
    '
    return $?
  fi
  return 2
}

existing_nginx_running() {
  {
    docker compose ps --status running --services 2>/dev/null || docker-compose ps --services 2>/dev/null
  } | grep -qx 'nginx'
}

configure_port() {
  local saved_port="" status
  if [ -f .env ]; then
    saved_port=$(sed -n 's/^NGINX_PORT=//p' .env | tail -1)
  fi

  if [ -n "$REQUESTED_PORT" ]; then
    PORT="$REQUESTED_PORT"
  elif [ -n "$saved_port" ]; then
    PORT="$saved_port"
  elif [ "$(id -u)" -eq 0 ]; then
    status=0
    port_in_use 80 || status=$?
    if [ "$status" -eq 1 ]; then
      PORT=80
      info "running as root, binding to port 80"
    else
      PORT=8880
    fi
  else
    # Unprivileged users can bind ports above 1024 without extra capabilities.
    PORT=8880
  fi

  if [[ ! "$PORT" =~ ^[0-9]+$ ]] || [ "$PORT" -lt 1 ] || [ "$PORT" -gt 65535 ]; then
    fatal "Invalid web port '${PORT}'. Choose a port from 1 to 65535 with PORT=xxxx ./install.sh"
  fi

  if port_in_use "$PORT"; then
    # A retry must be allowed to reuse the port owned by this installation.
    if [ "$PORT" = "$saved_port" ] && existing_nginx_running; then
      info "TCP port ${PORT} is already used by the existing SoundTime container"
    else
      fatal "TCP port ${PORT} is already in use. Choose another port with PORT=xxxx ./install.sh"
    fi
  else
    status=$?
    if [ "$status" -eq 2 ]; then
      warn "Could not check TCP port ${PORT}: install ss or netstat to detect collisions before startup"
    fi
  fi

  # The environment takes precedence over .env in Docker Compose. Keeping both
  # in sync also makes the selected port available to manual Compose commands.
  export NGINX_PORT="$PORT"
}

setup_directory() {
  if [ -d "$INSTALL_DIR/.git" ]; then
    info "Existing installation found at ${INSTALL_DIR}"
    info "Pulling latest changes..."
    cd "$INSTALL_DIR"
    git pull --ff-only origin main 2>/dev/null || warn "Could not fast-forward — using existing version"
    success "Repository updated"
  else
    info "Cloning SoundTime to ${INSTALL_DIR}..."
    git clone "$REPO_URL" "$INSTALL_DIR"
    success "Repository cloned"
  fi
  cd "$INSTALL_DIR"
}

# ── Generate secure .env ─────────────────────────────────────────
generate_secret() {
  # Generate a random 32-byte base64 secret
  if check_command openssl; then
    openssl rand -base64 32
  elif [ -r /dev/urandom ]; then
    head -c 32 /dev/urandom | base64 | tr -d '\n'
  else
    echo "Cannot generate secure credentials: install openssl or provide /dev/urandom." >&2
    return 1
  fi
}

setup_env() {
  if [ -f .env ]; then
    info "Existing .env file found — keeping your configuration"
    if ! grep -qx "NGINX_PORT=${PORT}" .env; then
      local updated
      updated=$(mktemp .env.port.XXXXXX)
      if grep -q '^NGINX_PORT=' .env; then
        sed "s/^NGINX_PORT=.*/NGINX_PORT=${PORT}/" .env > "$updated"
      else
        cat .env > "$updated"
        printf '\nNGINX_PORT=%s\n' "$PORT" >> "$updated"
      fi
      # Write through the original file to preserve its restrictive permissions.
      cat "$updated" > .env
      rm -f "$updated"
      success "NGINX_PORT=${PORT} saved in existing .env"
    fi
    success ".env preserved"
    return
  fi

  info "Generating secure .env configuration..."

  local jwt_secret
  jwt_secret=$(generate_secret)
  local postgres_password
  postgres_password=$(generate_secret | tr -dc 'a-zA-Z0-9' | head -c 24)

  (umask 077; cat > .env) << ENVFILE
# ──────────────────────────────────────────────────────────
#  SoundTime — Configuration
#  Generated by install.sh on $(date -u +"%Y-%m-%d %H:%M:%S UTC")
# ──────────────────────────────────────────────────────────

# ─── Database ───
POSTGRES_USER=soundtime
POSTGRES_PASSWORD=${postgres_password}
POSTGRES_DB=soundtime

# ─── Security ───
# Auto-generated secret — do NOT share this
JWT_SECRET=${jwt_secret}

# ─── Application ───
SOUNDTIME_DOMAIN=localhost
RUST_LOG=info

# ─── Storage ───
STORAGE_BACKEND=local
AUDIO_STORAGE_PATH=/data/music

# ─── Networking ───
NGINX_PORT=${PORT}
P2P_ENABLED=true
P2P_BIND_PORT=11204
P2P_LOCAL_DISCOVERY=true
# Use the same directory URL on the instances that should discover each other.
P2P_RENDEZVOUS_URL=
P2P_RENDEZVOUS_SERVER=false

# ─── Optional: S3 storage ───
# STORAGE_BACKEND=s3
# S3_ENDPOINT=
# S3_REGION=us-east-1
# S3_ACCESS_KEY=
# S3_SECRET_KEY=
# S3_BUCKET=
ENVFILE

  success ".env generated with secure random secrets"
}

# ── Pull & start ─────────────────────────────────────────────────
start_services() {
  info "Pulling Docker images (this may take a few minutes on first run)..."
  docker compose pull 2>/dev/null || docker-compose pull
  success "Images pulled"

  info "Starting SoundTime..."
  docker compose up -d 2>/dev/null || docker-compose up -d
  success "All services started"
}

# ── Wait for healthy ─────────────────────────────────────────────
wait_for_healthy() {
  info "Waiting for services to become healthy..."

  local probe=()
  if check_command curl; then
    probe=(curl -fsS --max-time 2)
  elif check_command wget; then
    probe=(wget -q -T 2 -O -)
  else
    warn "Install curl or wget to check backend readiness automatically"
    return
  fi

  local max_wait=60
  local waited=0

  while [ $waited -lt $max_wait ]; do
    if "${probe[@]}" http://localhost:8080/healthz &>/dev/null; then
      success "Backend is healthy"
      return
    fi
    sleep 2
    waited=$((waited + 2))
    printf "."
  done
  echo ""
  warn "Backend did not respond within ${max_wait}s — it may still be starting"
  warn "Check logs with: docker compose logs -f backend"
}

# ── Detect accessible URL ────────────────────────────────────────
valid_ipv4() {
  local ip="$1" octet
  local IFS='.'
  [[ "$ip" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]] || return 1
  for octet in $ip; do
    [ "$((10#$octet))" -le 255 ] || return 1
  done
}

detect_public_address() {
  local service candidate
  PUBLIC_ADDRESS=""
  PUBLIC_ADDRESS_IS_LOCAL=false

  if check_command curl; then
    for service in https://api.ipify.org https://ifconfig.me https://icanhazip.com; do
      if candidate=$(curl -4 -fsS --max-time 5 "$service" 2>/dev/null | tr -d '[:space:]') && valid_ipv4 "$candidate"; then
        PUBLIC_ADDRESS="$candidate"
        return
      fi
    done
  fi

  # NAT or restricted outbound access can hide the public address. Fall back
  # to the primary interface and make that limitation explicit in the output.
  if check_command hostname; then
    candidate=$(hostname -I 2>/dev/null | awk '{print $1}') || candidate=""
    if valid_ipv4 "$candidate"; then
      PUBLIC_ADDRESS="$candidate"
      PUBLIC_ADDRESS_IS_LOCAL=true
      return
    fi
  fi
  if check_command ip; then
    candidate=$(ip route get 1.1.1.1 2>/dev/null | awk '{print $7; exit}') || candidate=""
    if valid_ipv4 "$candidate"; then
      PUBLIC_ADDRESS="$candidate"
      PUBLIC_ADDRESS_IS_LOCAL=true
      return
    fi
  fi
  if [ "$(uname -s)" = "Darwin" ] && check_command ipconfig; then
    candidate=$(ipconfig getifaddr en0 2>/dev/null) || candidate=""
    if valid_ipv4 "$candidate"; then
      PUBLIC_ADDRESS="$candidate"
      PUBLIC_ADDRESS_IS_LOCAL=true
      return
    fi
  fi
  PUBLIC_ADDRESS="127.0.0.1"
  PUBLIC_ADDRESS_IS_LOCAL=true
}

detect_url() {
  detect_public_address

  echo ""
  printf "${GREEN}${BOLD}╔══════════════════════════════════════════════════════════╗${NC}\n"
  printf "${GREEN}${BOLD}║                                                          ║${NC}\n"
  printf "${GREEN}${BOLD}║   🎵  SoundTime is running!                              ║${NC}\n"
  printf "${GREEN}${BOLD}║                                                          ║${NC}\n"
  printf "${GREEN}${BOLD}╚══════════════════════════════════════════════════════════╝${NC}\n"
  echo ""
  printf "  ${GREEN}${BOLD}SoundTime is ready.${NC}\n\n"
  printf "  ${BOLD}Web address${NC}  ${CYAN}http://${PUBLIC_ADDRESS}:${PORT}/${NC}"
  if [ "$PUBLIC_ADDRESS_IS_LOCAL" = true ]; then
    printf " (local address — could not detect public IP)"
  fi
  printf "\n"
  printf "  ${BOLD}Local address${NC}  ${CYAN}http://127.0.0.1:${PORT}/${NC}\n"
  printf "  You can change the port with ${BOLD}PORT=xxxx ./install.sh${NC}\n"
  echo ""
  printf "  ${BOLD}What's next:${NC}\n"
  printf "    1. Open the URL above and create your account\n"
  printf "    2. The first user automatically becomes ${BOLD}admin${NC}\n"
  printf "    3. Upload your music and enjoy! 🎶\n"
  echo ""
  printf "  ${BOLD}Useful commands:${NC}\n"
  printf "    ${CYAN}cd ${INSTALL_DIR}${NC}\n"
  printf "    docker compose logs -f          ${YELLOW}# View logs${NC}\n"
  printf "    docker compose stop             ${YELLOW}# Stop services${NC}\n"
  printf "    docker compose up -d            ${YELLOW}# Start services${NC}\n"
  printf "    docker compose pull && docker compose up -d  ${YELLOW}# Update${NC}\n"
  echo ""
}

# ── Uninstall hint ───────────────────────────────────────────────
uninstall_hint() {
  printf "  ${BOLD}To uninstall:${NC}\n"
  printf "    cd ${INSTALL_DIR} && docker compose down -v && cd ~ && rm -rf ${INSTALL_DIR}\n"
  echo ""
}

# ── Main ─────────────────────────────────────────────────────────
main() {
  banner
  check_prerequisites
  echo ""
  setup_directory
  echo ""
  configure_port
  echo ""
  setup_env
  echo ""
  start_services
  echo ""
  wait_for_healthy
  detect_url
  uninstall_hint
}

main "$@"
