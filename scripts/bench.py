#!/usr/bin/env python3
"""Measure end-to-end HTTP transfers using curl, without Python in the data path.
Requires boto3 and curl. Run on a separate 10GbE client for a network result.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import uuid

import boto3
from botocore.config import Config

p=argparse.ArgumentParser(description=__doc__)
p.add_argument('--endpoint',default='http://127.0.0.1:8080')
p.add_argument('--mib',type=int,default=256,help='bytes per object, in MiB')
p.add_argument('--concurrency',type=int,default=4)
p.add_argument('--rounds',type=int,default=3)
p.add_argument('--source-dir',default=None,help='client payload directory; use fast local storage')
p.add_argument('--output',type=Path)
a=p.parse_args()
assert a.mib>0 and a.concurrency>0 and a.rounds>0
s3=boto3.client('s3',endpoint_url=a.endpoint,aws_access_key_id=os.environ['POCKET_ACCESS_KEY'],aws_secret_access_key=os.environ['POCKET_SECRET_KEY'],region_name='us-east-1',config=Config(signature_version='s3v4',s3={'addressing_style':'path'}))
bucket='bench-'+uuid.uuid4().hex[:16]
s3.create_bucket(Bucket=bucket)
results={'endpoint':a.endpoint,'bytes_per_object':a.mib*1024**2,'concurrency':a.concurrency,'rounds':[],'note':'HTTP application payload rate. Includes server commit/sync for upload; download may be page-cache resident. Does not prove physical NIC throughput.'}
try:
 with tempfile.TemporaryDirectory(dir=a.source_dir) as tmp:
  source=Path(tmp)/'payload'
  digest=hashlib.sha256()
  with source.open('wb') as f:
   for _ in range(a.mib):
    block=os.urandom(1024**2);digest.update(block);f.write(block)
  keys=[f'object-{n}' for n in range(a.concurrency)]
  puts=[s3.generate_presigned_url('put_object',Params={'Bucket':bucket,'Key':k},ExpiresIn=3600) for k in keys]
  gets=[s3.generate_presigned_url('get_object',Params={'Bucket':bucket,'Key':k},ExpiresIn=3600) for k in keys]
  def transfer(item):
   direction,url=item
   cmd=['curl','--fail','--silent','--show-error','--http1.1','--output','/dev/null']
   if direction=='upload':cmd+=['--upload-file',str(source)]
   subprocess.run(cmd+[url],check=True)
  for round_number in range(a.rounds):
   row={}
   for direction,urls in [('upload',puts),('download',gets)]:
    start=time.perf_counter()
    with ThreadPoolExecutor(max_workers=a.concurrency) as pool:list(pool.map(transfer,[(direction,u) for u in urls]))
    elapsed=time.perf_counter()-start
    row[direction]={'seconds':elapsed,'gbps':a.mib*1024**2*a.concurrency*8/elapsed/1e9}
   results['rounds'].append(row)
   print(json.dumps({'round':round_number+1,**row}),flush=True)
  for key in keys:
   body=s3.get_object(Bucket=bucket,Key=key)['Body'];h=hashlib.sha256()
   while block:=body.read(1024**2):h.update(block)
   assert h.digest()==digest.digest(),f'Integrity failure: {key}'
  results['sha256_verified']=True
finally:
 for page in s3.get_paginator('list_objects_v2').paginate(Bucket=bucket):
  objects=[{'Key':o['Key']} for o in page.get('Contents',[])]
  if objects:s3.delete_objects(Bucket=bucket,Delete={'Objects':objects})
 s3.delete_bucket(Bucket=bucket)
if a.output:
 a.output.parent.mkdir(parents=True,exist_ok=True)
 a.output.write_text(json.dumps(results,indent=2)+'\n')
