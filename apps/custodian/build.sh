#!/bin/sh
# Build the custodian spike .app: swiftc -> bundle -> ad-hoc sign with entitlements.
set -e
cd "$(dirname "$0")"
APP=build/Custodian.app
rm -rf build
mkdir -p "$APP/Contents/MacOS"
swiftc -O -o "$APP/Contents/MacOS/custodian" main.swift Approver.swift
cp Info.plist "$APP/Contents/Info.plist"
codesign --force --sign - --identifier com.dkat.mcp-macos.custodian \
  --entitlements custodian.entitlements "$APP"
echo "--- entitlements"
codesign -d --entitlements - "$APP" 2>&1 | sed -n '1,40p'
echo "--- designated requirement"
codesign -d -r- "$APP" 2>&1
