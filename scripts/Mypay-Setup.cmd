@echo off
title Mypay
echo This installs or updates Mypay on this computer.
echo.
powershell -NoProfile -ExecutionPolicy Bypass -Command "[Net.ServicePointManager]::SecurityProtocol = 'Tls12'; irm https://github.com/NamHuynh208/Mypay-qr-payment-checker/releases/latest/download/install.ps1 | iex"
echo.
pause
