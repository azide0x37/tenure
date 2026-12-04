Tenure @VERSION@ for Windows (64-bit)
=====================================

Tenure watches the shared folder where your servers send JVM dumps. It groups each IBM Java
or OpenJ9 heap dump with its matching diagnostic files and analyzes the heap on your laptop.


Watch a dump folder
-------------------

Open Tenure from its icon and select "Choose a folder to watch…". Pick the parent folder
on your mapped drive or network share, for example \\fileserver\jvm-dumps.

Leave "Analyze dumps as they arrive" on to analyze new incidents automatically. Tenure
waits for incoming files to stop changing. If a matching diagnostic file arrives later,
Tenure updates the same incident.
To inspect a heap already on the share, select the incident and click Analyze.

Tenure.exe is a single portable application for Windows 10 and 11 x64 with Direct3D 12
or Vulkan graphics. It runs as a standard user.

To remove it, delete Tenure.exe and the data folders described below.


Where it keeps its data
-----------------------

Normally:
  settings   %APPDATA%\Tenure\settings.toml
  cache      %LOCALAPPDATA%\Tenure\cache\   (generated files and indexes; capped, and can
                                              be cleared from Settings)

For portable mode, put an empty file named tenure.portable next to Tenure.exe. Tenure then
keeps its settings and analysis cache in a TenureData folder beside the executable.


Offline analysis
----------------

Windows uses your existing file-share access to read the dumps. Tenure runs all analysis
on your laptop. Local folders work fully offline. Tenure uses no AI, sends no telemetry,
and requires no internet connection.


Licences
--------

Tenure is licensed under the Apache License, Version 2.0. It includes open-source
components listed, with their licences, in THIRD-PARTY-NOTICES.txt.
