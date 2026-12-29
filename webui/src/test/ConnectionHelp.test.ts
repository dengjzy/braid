import { it, expect } from 'vitest';
import { connectionAdvice } from '../ConnectionHelp';

it('distinguishes a missing reply from a failed probe request', () => {
  expect(connectionAdvice(null,undefined,{error:'timeout'})).toContain('本机 Braid');
  expect(connectionAdvice(null,undefined,{result:{peer:'nas',rounds:[{links:{direct:null}}]}})).toContain('没有收到回包');
  expect(connectionAdvice(null,undefined,{pending:true})).toBeNull();
});
