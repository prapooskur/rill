#!/usr/bin/env python3
"""Verify the premade Compose service using an isolated disposable volume."""
import json
import os
import socket
import subprocess
import tempfile
import time
import uuid
from pathlib import Path
import boto3
from botocore.config import Config
import requests

project='pocket-check-'+uuid.uuid4().hex[:8]
with socket.socket() as s:
    s.bind(('127.0.0.1',0));port=s.getsockname()[1]
access='container-check';secret='disposable-container-check-secret'
env=dict(os.environ,POCKET_ACCESS_KEY=access,POCKET_SECRET_KEY=secret,POCKET_PORT=str(port))
with tempfile.TemporaryDirectory() as tmp:
    override=Path(tmp)/'compose.yml'
    override.write_text('services:\n  pocket:\n    image: pocket:rust\n')
    command=['docker','compose','-p',project,'-f','docker-compose.yml','-f',str(override)]
    def compose(*args):return subprocess.check_output(command+list(args),env=env,text=True).strip()
    try:
        compose('up','-d','--no-build')
        container=compose('ps','-q')
        for _ in range(60):
            status=json.loads(subprocess.check_output(['docker','inspect',container]))[0]
            if status['State'].get('Health',{}).get('Status')=='healthy':break
            time.sleep(1)
        else:raise AssertionError('Container failed health check')
        assert status['Config']['User']=='65532:65532'
        assert status['HostConfig']['ReadonlyRootfs'] is True
        endpoint=f'http://127.0.0.1:{port}'
        assert requests.get(endpoint+'/_ui/').status_code==200
        session=requests.Session()
        assert session.post(endpoint+'/_ui/login',json={'access':access,'secret':secret},headers={'X-Pocket-Request':'1'}).status_code==204
        assert session.get(endpoint+'/_ui/s3/').status_code==200
        s3=boto3.client('s3',endpoint_url=endpoint,aws_access_key_id=access,aws_secret_access_key=secret,region_name='us-east-1',config=Config(s3={'addressing_style':'path'}))
        s3.create_bucket(Bucket='persistent')
        payload=os.urandom(1024*1024)
        s3.put_object(Bucket='persistent',Key='survives-restart',Body=payload)
        compose('restart')
        for _ in range(100):
            try:
                if requests.get(endpoint+'/_health',timeout=.2).status_code==200:break
            except requests.RequestException:pass
            time.sleep(.1)
        assert s3.get_object(Bucket='persistent',Key='survives-restart')['Body'].read()==payload
        print('Compose health, non-root read-only container, UI, S3, and volume persistence passed.')
    finally:
        compose('down','-v')
