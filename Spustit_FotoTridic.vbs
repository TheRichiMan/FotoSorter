Set objShell = CreateObject("WScript.Shell")
strDir = CreateObject("Scripting.FileSystemObject").GetParentFolderName(WScript.ScriptFullName)
objShell.CurrentDirectory = strDir
objShell.Run """" & strDir & "\.venv\Scripts\pythonw.exe"" """ & strDir & "\main.py""", 0, False
