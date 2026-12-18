# Trial formula for #76, not a release: it installs the CLI and the egui window from
# one source tree, to see what a Homebrew install of both is like. It is never copied
# to luongnv89/homebrew-tap; desktop/README.md has the commands and the results.
# The formula users install is cmail.rb.
class CmailTrial < Formula
  desc "Trial of cmail together with its desktop window"
  homepage "https://github.com/luongnv89/cmail"
  # The commit that added the window (#75), so the results can be reproduced.
  url "https://github.com/luongnv89/cmail/archive/579a6b906e24f83e09df4a97502287f36c569a45.tar.gz"
  version "0.7.0-trial"
  sha256 "4426634de5410f22a4160cf5c5d356c48220ca48dde81ecbb8d4395ac845a90f"
  license "MIT"

  keg_only "it would replace the released cmail"

  depends_on "rust" => :build # 1.95 or later, for the window

  # The window loads these when it starts; the build links none of them. Where Homebrew
  # brings its own glibc, the distribution's copies are never found.
  on_linux do
    depends_on "libx11"
    depends_on "libxcursor"
    depends_on "libxi"
    depends_on "libxkbcommon"
    depends_on "mesa"
    depends_on "wayland"
  end

  def install
    system "cargo", "install", *std_cargo_args
    system "cargo", "install", *std_cargo_args(path: "desktop")
    return unless OS.mac?

    # `open` and Finder run a bare program in Terminal; a bundle opens as its own app.
    contents = prefix/"cmail trial.app/Contents"
    (contents/"MacOS").mkpath
    cp [bin/"cmail-app", bin/"cmail"], contents/"MacOS" # the window runs the cmail next to it
    (contents/"Info.plist").write <<~XML
      <?xml version="1.0" encoding="UTF-8"?>
      <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
      <plist version="1.0">
      <dict>
        <key>CFBundleExecutable</key><string>cmail-app</string>
        <key>CFBundleIdentifier</key><string>io.github.luongnv89.cmail-trial</string>
        <key>CFBundleName</key><string>cmail trial</string>
        <key>CFBundlePackageType</key><string>APPL</string>
      </dict>
      </plist>
    XML
    # The linker signs programs, not bundles; without this, codesign calls the bundle invalid.
    # On Intel the linker signs nothing, and codesign refuses a bundle that holds an
    # unsigned program, so sign cmail first. Signing the bundle also signs cmail-app.
    system "codesign", "--force", "--sign", "-", contents/"MacOS/cmail"
    system "codesign", "--force", "--sign", "-", contents.parent
  end

  test do
    assert_match "cmail 0.7.0", shell_output("#{bin}/cmail --version")
    # --help opens no window, so this also passes without a display.
    assert_match "Usage: cmail-app", shell_output("#{bin}/cmail-app --help")
    system "codesign", "--verify", "--deep", "--strict", prefix/"cmail trial.app" if OS.mac?
  end
end
