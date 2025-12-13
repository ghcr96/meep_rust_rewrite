#!/bin/bash

# Meep Discord Music Bot Installation Script
# For Proxmox containers running Debian/Ubuntu

set -euo pipefail  # Exit on error/undefined vars/pipe failures
IFS=$'\n\t'

echo "🎵 Installing Meep Discord Music Bot..."
echo "======================================"

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# Function to print colored output
print_status() {
    echo -e "${BLUE}[INFO]${NC} $1"
}

print_success() {
    echo -e "${GREEN}[SUCCESS]${NC} $1"
}

print_warning() {
    echo -e "${YELLOW}[WARNING]${NC} $1"
}

print_error() {
    echo -e "${RED}[ERROR]${NC} $1"
}

# Check if running as root
if [[ $EUID -eq 0 ]]; then
   print_warning "Running as root detected!"
   print_warning "It's recommended to run as a regular user for security reasons."
   read -p "Do you want to continue as root? (y/N): " -n 1 -r
   echo
   if [[ ! $REPLY =~ ^[Yy]$ ]]; then
       print_status "Please run as a regular user with sudo privileges."
       exit 1
   fi
   print_status "Continuing as root..."
   ROOT_USER=true
else
   ROOT_USER=false
fi

# Detect OS
if [ -f /etc/os-release ]; then
    . /etc/os-release
    OS=$NAME
    VER=$VERSION_ID
else
    print_error "Cannot detect OS. This script supports Debian/Ubuntu systems."
    exit 1
fi

print_status "Detected OS: $OS $VER"

HAS_SYSTEMCTL=0
if command -v systemctl >/dev/null 2>&1; then
    HAS_SYSTEMCTL=1
fi

# Verify Python version
if ! command -v python3 >/dev/null 2>&1; then
    print_error "python3 is not installed. Please install Python 3.8+ and re-run."
    exit 1
fi

PY_VER="$(python3 -c 'import sys; print(".".join(map(str, sys.version_info[:3])))')"
if python3 - <<'EOF' 2>/dev/null; then
import sys
sys.exit(0 if sys.version_info >= (3, 8) else 1)
EOF
then
    print_status "Detected Python $PY_VER"
else
    print_error "Python $PY_VER detected; Python 3.8+ is required."
    exit 1
fi

# Update system packages
print_status "Updating system packages..."
if [ "$ROOT_USER" = true ]; then
    apt update && apt upgrade -y
else
    sudo apt update && sudo apt upgrade -y
fi

# Install system dependencies
print_status "Installing system dependencies..."
if [ "$ROOT_USER" = true ]; then
    apt install -y \
        python3 \
        python3-pip \
        python3-venv \
        git \
        ffmpeg \
        opus-tools \
        libopus0 \
        libopus-dev \
        curl \
        wget \
        systemd
else
    sudo apt install -y \
        python3 \
        python3-pip \
        python3-venv \
        git \
        ffmpeg \
        opus-tools \
        libopus0 \
        libopus-dev \
        curl \
        wget \
        systemd
fi

print_success "System dependencies installed"

# Set up directory structure
if [ "$ROOT_USER" = true ]; then
    MEEP_DIR="/opt/meep-bot"
else
    MEEP_DIR="$HOME/meep-bot"
fi
print_status "Setting up Meep directory at $MEEP_DIR"

if [ -d "$MEEP_DIR" ]; then
    print_warning "Directory $MEEP_DIR already exists"
else
    mkdir -p "$MEEP_DIR"
fi
cd "$MEEP_DIR"

# Initialize Git repository or clone from remote
print_status "Setting up Git repository..."
GIT_REPO="https://github.com/ghcr96/musicbot.git"
if [ ! -d ".git" ]; then
    print_status "Cloning from $GIT_REPO"
    git clone "$GIT_REPO" .
else
    read -p "Existing repo detected. Pull latest changes? (Y/n): " -n 1 -r
    echo
    if [[ ! $REPLY =~ ^[Nn]$ ]]; then
        git pull --ff-only || { print_warning "Git pull failed; please resolve manually."; }
    else
        print_status "Skipping git pull."
    fi
fi

# Set up Git configuration locally if missing
if [ -z "$(git config user.name)" ]; then
    read -p "Enter your Git username (for this repo): " GIT_USERNAME
    git config user.name "$GIT_USERNAME"
fi

if [ -z "$(git config user.email)" ]; then
    read -p "Enter your Git email (for this repo): " GIT_EMAIL
    git config user.email "$GIT_EMAIL"
fi

print_success "Git repository ready"

# Create Python virtual environment
print_status "Creating Python virtual environment..."
python3 -m venv --upgrade-deps musicbot-venv
source musicbot-venv/bin/activate

# Install Python dependencies
if [ -f "requirements.txt" ]; then
    print_status "Installing Python dependencies from requirements.txt..."
    python3 -m pip install --upgrade pip
    python3 -m pip install -r requirements.txt
else
    print_error "requirements.txt not found; please ensure repository files are present."
    exit 1
fi

print_success "Python dependencies installed"

# Create .env file if it doesn't exist
if [ ! -f ".env" ]; then
    print_status "Creating .env file..."
    read -s -p "Enter your Discord bot token: " DISCORD_TOKEN
    echo
    read -p "Optional: custom ffmpeg path (leave blank to use default 'ffmpeg'): " FFMPEG_EXECUTABLE
    cat > .env << EOF
DISCORD_TOKEN=$DISCORD_TOKEN
${FFMPEG_EXECUTABLE:+FFMPEG_EXECUTABLE=$FFMPEG_EXECUTABLE}
EOF
    print_success ".env file created"
else
    print_warning ".env file already exists, skipping token setup"
fi

# Create systemd service (optional if systemd is available)
if [ "$HAS_SYSTEMCTL" -eq 1 ]; then
    print_status "Creating systemd service..."
    SERVICE_USER="$USER"
    if [ "$ROOT_USER" = true ]; then
        SERVICE_USER="root"
    fi

    if [ "$ROOT_USER" = true ]; then
        tee /etc/systemd/system/meep-bot.service > /dev/null << EOF
[Unit]
Description=Meep Discord Music Bot
After=network.target

[Service]
Type=simple
User=$SERVICE_USER
WorkingDirectory=$MEEP_DIR
Environment=PATH=$MEEP_DIR/musicbot-venv/bin
ExecStart=$MEEP_DIR/musicbot-venv/bin/python musicbot.py
Restart=always
RestartSec=10

[Install]
WantedBy=multi-user.target
EOF
    else
        sudo tee /etc/systemd/system/meep-bot.service > /dev/null << EOF
[Unit]
Description=Meep Discord Music Bot
After=network.target

[Service]
Type=simple
User=$SERVICE_USER
WorkingDirectory=$MEEP_DIR
Environment=PATH=$MEEP_DIR/musicbot-venv/bin
ExecStart=$MEEP_DIR/musicbot-venv/bin/python musicbot.py
Restart=always
RestartSec=10

[Install]
WantedBy=multi-user.target
EOF
    fi

    # Reload systemd and enable service
    if [ "$ROOT_USER" = true ]; then
        systemctl daemon-reload
        systemctl enable meep-bot.service
    else
        sudo systemctl daemon-reload
        sudo systemctl enable meep-bot.service
    fi

    print_success "Systemd service created and enabled"
else
    print_warning "systemctl not found; skipping systemd service setup."
    print_warning "You can run the bot manually with: source musicbot-venv/bin/activate && python musicbot.py"
fi

# Create update script
print_status "Creating update script..."
if [ "$ROOT_USER" = true ]; then
    cat > update.sh << 'EOF'
#!/bin/bash
# Meep Bot Update Script

echo "🔄 Updating Meep Bot..."
cd "$(dirname "$0")"

# Stop the service if available
if command -v systemctl >/dev/null 2>&1; then
  systemctl stop meep-bot.service || true
fi

# Pull latest changes from Git
git pull --ff-only

# Activate virtual environment
source musicbot-venv/bin/activate

# Update dependencies
python3 -m pip install --upgrade pip
python3 -m pip install -r requirements.txt --upgrade

# Start the service if available
if command -v systemctl >/dev/null 2>&1; then
  systemctl start meep-bot.service
else
  echo "systemctl not available; start manually with: source musicbot-venv/bin/activate && python musicbot.py"
fi

echo "✅ Meep Bot updated and restarted"
EOF
else
    cat > update.sh << 'EOF'
#!/bin/bash
# Meep Bot Update Script

echo "🔄 Updating Meep Bot..."
cd "$(dirname "$0")"

# Stop the service if available
if command -v systemctl >/dev/null 2>&1; then
  sudo systemctl stop meep-bot.service || true
fi

# Pull latest changes from Git
git pull --ff-only

# Activate virtual environment
source musicbot-venv/bin/activate

# Update dependencies
python3 -m pip install --upgrade pip
python3 -m pip install -r requirements.txt --upgrade

# Start the service if available
if command -v systemctl >/dev/null 2>&1; then
  sudo systemctl start meep-bot.service
else
  echo "systemctl not available; start manually with: source musicbot-venv/bin/activate && python musicbot.py"
fi

echo "✅ Meep Bot updated and restarted"
EOF
fi

chmod +x update.sh
print_success "Update script created"

# Create start/stop scripts if systemd is available
if [ "$HAS_SYSTEMCTL" -eq 1 ]; then
    if [ "$ROOT_USER" = true ]; then
        cat > start.sh << EOF
#!/bin/bash
systemctl start meep-bot.service
echo "✅ Meep Bot started"
EOF

        cat > stop.sh << EOF
#!/bin/bash
systemctl stop meep-bot.service
echo "⏹ Meep Bot stopped"
EOF

        cat > status.sh << EOF
#!/bin/bash
systemctl status meep-bot.service
EOF

        cat > logs.sh << EOF
#!/bin/bash
journalctl -u meep-bot.service -f
EOF
    else
        cat > start.sh << EOF
#!/bin/bash
sudo systemctl start meep-bot.service
echo "✅ Meep Bot started"
EOF

        cat > stop.sh << EOF
#!/bin/bash
sudo systemctl stop meep-bot.service
echo "⏹ Meep Bot stopped"
EOF

        cat > status.sh << EOF
#!/bin/bash
sudo systemctl status meep-bot.service
EOF

        cat > logs.sh << EOF
#!/bin/bash
sudo journalctl -u meep-bot.service -f
EOF
    fi

    chmod +x start.sh stop.sh status.sh logs.sh
    print_success "Management scripts created"
else
    print_warning "systemctl not found; management scripts not created. Run manually with:"
    print_status "  source musicbot-venv/bin/activate && python musicbot.py"
fi

# Final setup instructions
echo
echo "🎉 Installation Complete!"
echo "========================"
echo
print_status "Meep Discord Bot has been installed to: $MEEP_DIR"
print_status "Virtual environment: $MEEP_DIR/musicbot-venv"
if [ "$HAS_SYSTEMCTL" -eq 1 ]; then
  print_status "Service name: meep-bot.service"
  echo
  print_status "Management commands:"
  echo "  ./start.sh    - Start the bot"
  echo "  ./stop.sh     - Stop the bot"
  echo "  ./status.sh   - Check bot status"
  echo "  ./logs.sh     - View bot logs"
  echo "  ./update.sh   - Update from Git"
  echo
  print_status "Systemd commands:"
  echo "  sudo systemctl start meep-bot    - Start the bot"
  echo "  sudo systemctl stop meep-bot     - Stop the bot"
  echo "  sudo systemctl restart meep-bot  - Restart the bot"
  echo "  sudo systemctl status meep-bot   - Check status"
else
  print_warning "systemctl not detected; start manually:"
  print_status "  source musicbot-venv/bin/activate && python musicbot.py"
  print_status "Use ./update.sh to pull/pip updates (does not manage a service)."
fi
echo
if [ ! -f "musicbot.py" ]; then
    print_warning "musicbot.py not found in current directory"
    print_status "Make sure to add your bot files to this directory"
    print_status "Or clone from your Git repository"
fi

print_status "To start the bot now, run: ./start.sh"
print_status "To view logs, run: ./logs.sh"

echo
print_success "Installation completed successfully! 🎵"
