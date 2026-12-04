Tenure @VERSION@ for Windows (64-bit)
=====================================

Tenure reads IBM and OpenJ9 dump sets - heap dumps (PHD and HPROF), javacores, Snap traces
and system cores - finds the files that belong together, and shows what is holding the heap.


Running it
----------

Tenure.exe is the whole program. There is nothing to install and it needs no administrator
rights: copy it anywhere you can write (your Desktop, a project folder, a USB stick) and
double-click it. It runs on Windows 10 and Windows 11, 64-bit, and draws with the graphics
card through Direct3D 12 (Vulkan if Direct3D 12 is unavailable).

To remove it, delete Tenure.exe and the data folders described below.


Where it keeps its data
-----------------------

Normally:
  settings   %APPDATA%\Tenure\settings.toml
  cache      %LOCALAPPDATA%\Tenure\cache\   (generated files and indexes; capped, and can
                                              be cleared from Settings)

Portable mode: put an empty file named  tenure.portable  in the same folder as Tenure.exe.
Settings and cache then live in a  TenureData  folder beside it and nothing is written
anywhere else - useful on a USB stick or a shared drive.


Network
-------

Tenure never uses the network. It opens no connections, sends no telemetry and checks for
no updates. Dumps you open stay on this machine.


Command line
------------

  Tenure.exe [FOLDER]           open, and watch, a folder of dump files
  Tenure.exe --watch FOLDER     the same
  Tenure.exe --theme light|dark|system
  Tenure.exe --version          print the version and exit
  Tenure.exe --self-test        run the built-in checks, print the results and exit
  Tenure.exe --demo             start with synthetic data, to look around

From Command Prompt or PowerShell, --version and --self-test print to that window.


Licences
--------

Tenure is licensed under the Apache License, Version 2.0. It includes open-source
components listed, with their licences, in THIRD-PARTY-NOTICES.txt.
