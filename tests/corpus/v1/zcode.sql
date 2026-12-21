CREATE TABLE session(id TEXT PRIMARY KEY,project_id TEXT,slug TEXT,directory TEXT,path TEXT,
title TEXT,version TEXT,permission TEXT,time_created INTEGER,time_updated INTEGER,
task_type TEXT,title_source TEXT,parent_id TEXT);
CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,time_created INTEGER,
time_updated INTEGER,data TEXT,sequence INTEGER);
CREATE TABLE part(id TEXT PRIMARY KEY,message_id TEXT,session_id TEXT,time_created INTEGER,
time_updated INTEGER,data TEXT,sequence INTEGER);
CREATE TABLE session_entry(id TEXT PRIMARY KEY,session_id TEXT,type TEXT,
time_created INTEGER,time_updated INTEGER,data TEXT);
